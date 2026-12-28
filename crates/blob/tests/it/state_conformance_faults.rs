//! The state store conformance kit seen failing
//! (docs/specs/state-store/SPEC.md, AC-2): a small store that is correct
//! with no fault, and planted faults that each make one named check fail.
//!
//! Checks with no planted fault here, and why: `read_absent`,
//! `create_applies` and `create_then_read` fail on any store that cannot
//! hold a register at all, and are seen failing by the used-prefix test; `shared_*` cross-client checks are
//! planted together by two stores that do not share their view
//! (`a_client_that_misses_another_clients_write_is_caught`).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Barrier, Mutex};

use oss_blob::register::{ABSENT_GENERATION, RegisterRead, initial_generation};
use oss_blob::state::conformance::{RACERS, Violation, check, check_shared, check_size_bound};
use oss_blob::store::ListPage;
use oss_blob::{BlobError, BlobResult, MemState, StateStore, SwapOutcome};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    SwapIgnoresGeneration,
    CreateOverwrites,
    ListIgnoresCursor,
    ListNeverTruncates,
    ListTruncatesWhenFull,
    ListCountsWrong,
    ListReversed,
    ListNoSize,
    ListEmptyBeforePrefix,
    DeletedStillListed,
    DeleteIgnoresGeneration,
    DeleteAbsentIsTrue,
    DeleteKeepsValue,
    ConstantFirstGeneration,
    GenerationDecreases,
    SwapFromAbsentRefused,
    SwapAbsentKeyCreates,
    SwapLosesValue,
    ConflictNamesWrongGeneration,
    ConflictStillWrites,
    NonAtomicSwap,
    RaceLostUpdate,
    SizeBoundTooHigh,
    AcceptsOversize,
    CreateAcceptsOversize,
    BigValueTruncated,
    ListStaleSize,
    ListCursorMustExist,
    RaceAlwaysAmbiguous,
    SwapFromAbsentConstant,
    DeleteAbsentGenerationIsTrue,
    ShortReadUnnamed,
}

struct Toy {
    map: Mutex<BTreeMap<String, (u64, Vec<u8>)>>,
    ghosts: Mutex<BTreeSet<String>>,
    created_len: Mutex<BTreeMap<String, usize>>,
    fault: Fault,
    barrier: Barrier,
    written: Barrier,
    first_racer: AtomicBool,
}

impl Toy {
    fn new(fault: Fault) -> Self {
        Self {
            map: Mutex::new(BTreeMap::new()),
            ghosts: Mutex::new(BTreeSet::new()),
            created_len: Mutex::new(BTreeMap::new()),
            fault,
            barrier: Barrier::new(RACERS),
            written: Barrier::new(RACERS),
            first_racer: AtomicBool::new(true),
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

    fn next(&self, expected: u64) -> BlobResult<u64> {
        match expected {
            ABSENT_GENERATION => self.first(),
            g => Ok(g.saturating_add(1)),
        }
    }

    // Every racer checks before any writes: the barrier makes the
    // check-then-write race certain instead of likely. With a lost update,
    // the racer that claims the win writes first and the rest overwrite it
    // after the second barrier, so the winner's value is always lost.
    fn racy_swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let checked = self.held(key) == expected;
        self.barrier.wait();
        if !checked {
            return Ok(SwapOutcome::Conflict(None));
        }
        let next = self.next(expected)?;
        let first = self.first_racer.swap(false, Ordering::SeqCst);
        let write = || {
            self.map
                .lock()
                .unwrap()
                .insert(key.into(), (next, value.into()));
        };
        if self.fault == Fault::RaceLostUpdate {
            if first {
                write();
            }
            self.written.wait();
            if !first {
                write();
                return Ok(SwapOutcome::Conflict(None));
            }
        } else {
            write();
        }
        Ok(SwapOutcome::Applied(next))
    }
}

impl StateStore for Toy {
    fn max_value(&self) -> usize {
        match self.fault {
            Fault::SizeBoundTooHigh => 2048,
            _ => 1024,
        }
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let map = self.map.lock().unwrap();
        let Some((g, v)) = map.get(key) else {
            return Ok(None);
        };
        let v = match self.fault {
            Fault::BigValueTruncated if v.len() > 64 => &v[..64],
            _ => &v[..],
        };
        let Some(front) = buf.get_mut(..v.len()) else {
            return Err(BlobError::InvalidArgument(match self.fault {
                Fault::ShortReadUnnamed => "does not fit",
                _ => oss_blob::register::SHORT_BUFFER,
            }));
        };
        front.copy_from_slice(v);
        Ok(Some(RegisterRead {
            generation: *g,
            len: v.len(),
        }))
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let racing = key.contains("/race/");
        if racing && self.fault == Fault::RaceAlwaysAmbiguous && expected != ABSENT_GENERATION {
            return Err(BlobError::Unavailable);
        }
        let racy = matches!(self.fault, Fault::NonAtomicSwap | Fault::RaceLostUpdate);
        if racy && racing {
            return self.racy_swap(key, expected, value);
        }
        let over = match self.fault {
            Fault::AcceptsOversize => usize::MAX,
            Fault::SizeBoundTooHigh => 1024,
            _ => self.max_value(),
        };
        if value.len() > over {
            return Err(BlobError::InvalidArgument("too long"));
        }
        let mut map = self.map.lock().unwrap();
        let held = map.get(key).map_or(ABSENT_GENERATION, |e| e.0);
        let expected = match self.fault {
            Fault::SwapIgnoresGeneration => held,
            Fault::SwapAbsentKeyCreates if held == ABSENT_GENERATION => held,
            _ => expected,
        };
        if held != expected {
            if self.fault == Fault::ConflictStillWrites && held != ABSENT_GENERATION {
                map.insert(key.into(), (held, value.into()));
            }
            let named = match self.fault {
                Fault::ConflictNamesWrongGeneration => held.wrapping_add(3),
                _ => held,
            };
            return Ok(SwapOutcome::Conflict(Some(named)));
        }
        let next = match (held, self.fault) {
            (ABSENT_GENERATION, Fault::SwapFromAbsentRefused) => {
                return Ok(SwapOutcome::Conflict(Some(held)));
            }
            (g, Fault::GenerationDecreases) if g != ABSENT_GENERATION => g.saturating_sub(1),
            (ABSENT_GENERATION, Fault::SwapFromAbsentConstant) => 1 << 32,
            (g, _) => self.next(g)?,
        };
        let stored = match self.fault {
            Fault::SwapLosesValue if held != ABSENT_GENERATION => {
                map.get(key).map(|e| e.1.clone()).unwrap_or_default()
            }
            _ => value.into(),
        };
        map.insert(key.into(), (next, stored));
        Ok(SwapOutcome::Applied(next))
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let over = match self.fault {
            Fault::SizeBoundTooHigh => 1024,
            Fault::CreateAcceptsOversize => usize::MAX,
            _ => self.max_value(),
        };
        if value.len() > over {
            return Err(BlobError::InvalidArgument("too long"));
        }
        self.created_len
            .lock()
            .unwrap()
            .insert(key.into(), value.len());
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
            (None, Fault::DeleteAbsentGenerationIsTrue) => expected == ABSENT_GENERATION,
            (Some(_), Fault::DeleteIgnoresGeneration) => true,
            (Some(g), _) => g == expected,
            (None, _) => false,
        };
        if ok && self.fault != Fault::DeleteKeepsValue {
            map.remove(key);
            if self.fault == Fault::DeletedStillListed {
                self.ghosts.lock().unwrap().insert(key.into());
            }
        }
        Ok(ok)
    }

    // LIST: in memory.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        if max_keys == 0 {
            return Err(BlobError::InvalidArgument("empty page"));
        }
        if self.fault == Fault::ListEmptyBeforePrefix && start_after.is_some_and(|a| a < prefix) {
            return Ok(ListPage {
                keys: 0,
                truncated: false,
            });
        }
        let map = self.map.lock().unwrap();
        let after = match self.fault {
            Fault::ListIgnoresCursor => None,
            Fault::ListCursorMustExist => start_after.filter(|a| map.contains_key(*a)),
            _ => start_after,
        };
        let ghosts = self.ghosts.lock().unwrap();
        let created = self.created_len.lock().unwrap();
        let mut all: BTreeMap<&str, u64> = map
            .iter()
            .map(|(k, (_, v))| {
                let len = match (self.fault, created.get(k)) {
                    (Fault::ListStaleSize, Some(n)) => *n,
                    _ => v.len(),
                };
                (k.as_str(), (len as u64).saturating_add(8))
            })
            .collect();
        for g in ghosts.iter() {
            all.entry(g.as_str()).or_insert(8);
        }
        let from = match after {
            Some(a) if a >= prefix => Bound::Excluded(a),
            _ => Bound::Included(prefix),
        };
        let mut keys: Vec<(&str, u64)> = all
            .range::<str, _>((from, Bound::Unbounded))
            .map(|(k, n)| (*k, *n))
            .take_while(|(k, _)| k.starts_with(prefix))
            .collect();
        let more = keys.len() > max_keys;
        keys.truncate(max_keys);
        if self.fault == Fault::ListReversed {
            keys.reverse();
        }
        for (k, n) in &keys {
            visit(
                k,
                if self.fault == Fault::ListNoSize {
                    0
                } else {
                    *n
                },
            );
        }
        let truncated = match self.fault {
            Fault::ListNeverTruncates => false,
            Fault::ListTruncatesWhenFull => keys.len() == max_keys,
            _ => more,
        };
        let n = keys
            .len()
            .saturating_add(usize::from(self.fault == Fault::ListCountsWrong));
        Ok(ListPage { keys: n, truncated })
    }
}

fn violation(fault: Fault) -> Violation {
    let toy = Toy::new(fault);
    check(&toy, "t/")
        .and_then(|()| check_size_bound(&toy, "t/"))
        .err()
        .unwrap_or_else(|| panic!("{fault:?} passes the kit"))
}

#[test]
fn the_toy_store_without_a_fault_passes_every_kit() {
    let toy = Toy::new(Fault::None);
    check(&toy, "t/").unwrap();
    check_size_bound(&toy, "t/").unwrap();
    check_shared(&toy, &toy, "t/").unwrap();
}

#[test]
fn mem_state_passes_and_cleans_up() {
    let state = MemState::new(64 << 20);
    check(&state, "t/").unwrap();
    check_size_bound(&state, "t/").unwrap();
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
        (Fault::ListTruncatesWhenFull, "list_page_exact"),
        (Fault::ListCountsWrong, "list_counts_keys"),
        (Fault::ListReversed, "list_in_byte_order"),
        (Fault::ListNoSize, "list_reports_size"),
        (Fault::ListEmptyBeforePrefix, "list_cursor_before_prefix"),
        (Fault::DeletedStillListed, "list_after_delete"),
        (Fault::DeleteIgnoresGeneration, "delete_wrong_generation"),
        (Fault::DeleteAbsentIsTrue, "delete_absent_is_false"),
        (Fault::DeleteKeepsValue, "delete_current"),
        (
            Fault::ConstantFirstGeneration,
            "recreate_refuses_old_generation",
        ),
        (Fault::GenerationDecreases, "swap_generation_increases"),
        (Fault::SwapFromAbsentRefused, "swap_from_absent_creates"),
        (Fault::SwapAbsentKeyCreates, "swap_absent_key_conflicts"),
        (Fault::SwapLosesValue, "swap_current_applies"),
        (Fault::ConflictNamesWrongGeneration, "conflict_names_held"),
        (Fault::ConflictStillWrites, "swap_stale_conflicts"),
        (Fault::NonAtomicSwap, "race_one_applies"),
        (Fault::RaceLostUpdate, "race_winner_holds"),
        (Fault::SizeBoundTooHigh, "max_value_accepted"),
        (Fault::AcceptsOversize, "over_max_value_refused"),
        (
            Fault::CreateAcceptsOversize,
            "over_max_value_create_refused",
        ),
        (Fault::BigValueTruncated, "max_value_reads_back"),
        (Fault::ListStaleSize, "list_size_after_swap"),
        (Fault::ListCursorMustExist, "list_cursor_between_keys"),
        (Fault::RaceAlwaysAmbiguous, "race_never_settles"),
        (
            Fault::SwapFromAbsentConstant,
            "swap_recreate_refuses_old_generation",
        ),
        (
            Fault::DeleteAbsentGenerationIsTrue,
            "delete_absent_is_false",
        ),
        (Fault::ShortReadUnnamed, "short_read_refused_as_short"),
    ];
    for (fault, want) in cases {
        assert_eq!(violation(fault).check, want, "{fault:?}");
    }
}

#[test]
fn a_client_that_misses_another_clients_write_is_caught() {
    let (a, b) = (Toy::new(Fault::None), Toy::new(Fault::None));
    let v = check_shared(&a, &b, "t/").unwrap_err();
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
