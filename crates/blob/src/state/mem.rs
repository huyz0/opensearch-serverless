//! [`MemState`]: registers in memory, for tests and simulation. Not
//! durable: a process restart loses them.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::Watched;
use super::feed::FeedLog;

use super::StateStore;
use crate::error::{BlobError, BlobResult};
use crate::register::{
    ABSENT_GENERATION, GENERATION_BYTES, MAX_REGISTER_VALUE, RegisterRead, SwapOutcome,
    initial_generation, next_generation,
};
use crate::store::{ListPage, MAX_LIST_KEYS, check_key};

/// Bytes charged for each register beyond its key and value: the map node,
/// the generation and two heap headers, rounded up.
pub const ENTRY_OVERHEAD: usize = 96;

fn charge(key: &str, value: &[u8]) -> usize {
    key.len()
        .saturating_add(value.len())
        .saturating_add(ENTRY_OVERHEAD)
}

/// Registers in a byte-ordered map, bounded by the bytes of keys and
/// values it holds plus [`ENTRY_OVERHEAD`] for each register.
#[derive(Debug)]
pub struct MemState {
    inner: Mutex<Inner>,
    // Woken at every change, for held watches.
    changed: Condvar,
    max_bytes: usize,
}

#[derive(Debug)]
struct Inner {
    registers: BTreeMap<String, (u64, Vec<u8>)>,
    bytes: usize,
    feed: FeedLog,
}

/// The changes a [`MemState`] keeps for watches.
pub const MEM_FEED_EVENTS: usize = 4_096;

impl MemState {
    /// An empty store that holds at most `max_bytes` of keys and values;
    /// a write past that is [`BlobError::CapacityExceeded`].
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                // ALLOC: none until a write; bounded by max_bytes.
                registers: BTreeMap::new(),
                bytes: 0,
                feed: FeedLog::new(MEM_FEED_EVENTS),
            }),
            changed: Condvar::new(),
            max_bytes,
        }
    }

    /// Bytes charged now: keys, values and [`ENTRY_OVERHEAD`] each.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    // A panic while the lock was held leaves the map whole: every change
    // below is one insert or remove after all checks pass.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Stores `value` at `generation`, charging the bytes it adds.
    fn put(&self, inner: &mut Inner, key: &str, generation: u64, value: &[u8]) -> BlobResult<()> {
        let old = inner.registers.get(key).map_or(0, |(_, v)| charge(key, v));
        let after = inner
            .bytes
            .saturating_sub(old)
            .saturating_add(charge(key, value));
        if after > self.max_bytes {
            return Err(BlobError::CapacityExceeded);
        }
        // ALLOC: key and value, each bounded by check_value and max_bytes.
        inner
            .registers
            .insert(key.to_owned(), (generation, value.to_vec()));
        inner.bytes = after;
        inner.feed.note(key, Some(generation));
        self.changed.notify_all();
        Ok(())
    }
}

// The length an object store lists for a register of `len` value bytes.
fn stored_len(len: usize) -> u64 {
    u64::try_from(len.saturating_add(GENERATION_BYTES)).unwrap_or(u64::MAX)
}

fn check_value(value: &[u8]) -> BlobResult<()> {
    if value.len() > MAX_REGISTER_VALUE {
        return Err(BlobError::InvalidArgument("register value too long"));
    }
    Ok(())
}

impl StateStore for MemState {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        check_key(key)?;
        let inner = self.lock();
        let Some((generation, value)) = inner.registers.get(key) else {
            return Ok(None);
        };
        let Some(front) = buf.get_mut(..value.len()) else {
            return Err(BlobError::InvalidArgument(
                "register does not fit the buffer",
            ));
        };
        front.copy_from_slice(value);
        Ok(Some(RegisterRead {
            generation: *generation,
            len: value.len(),
        }))
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        check_key(key)?;
        check_value(value)?;
        let mut inner = self.lock();
        let held = inner.registers.get(key).map(|(g, _)| *g);
        if held.unwrap_or(ABSENT_GENERATION) != expected {
            return Ok(SwapOutcome::Conflict(Some(
                held.unwrap_or(ABSENT_GENERATION),
            )));
        }
        let generation = next_generation(expected)?;
        self.put(&mut inner, key, generation, value)?;
        Ok(SwapOutcome::Applied(generation))
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        check_key(key)?;
        check_value(value)?;
        let mut inner = self.lock();
        if let Some((held, _)) = inner.registers.get(key) {
            return Ok(SwapOutcome::Conflict(Some(*held)));
        }
        let generation = initial_generation()?;
        self.put(&mut inner, key, generation, value)?;
        Ok(SwapOutcome::Applied(generation))
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        check_key(key)?;
        let mut inner = self.lock();
        match inner.registers.get(key) {
            Some((held, _)) if *held == expected => {}
            _ => return Ok(false),
        }
        if let Some((_, value)) = inner.registers.remove(key) {
            inner.bytes = inner.bytes.saturating_sub(charge(key, &value));
        }
        inner.feed.note(key, None);
        self.changed.notify_all();
        Ok(true)
    }

    // LIST: a walk of the in-memory map; no store request.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        let inner = self.lock();
        let from = match start_after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let mut matching = inner
            .registers
            .range::<str, _>((from, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix));
        let (mut keys, mut bytes) = (0_usize, 0_usize);
        for (key, (generation, value)) in matching.by_ref() {
            visit(key, *generation, value);
            keys = keys.saturating_add(1);
            bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
            if bytes >= max_bytes || keys >= MAX_LIST_KEYS {
                break;
            }
        }
        Ok(Some(ListPage {
            keys,
            truncated: matching.next().is_some(),
        }))
    }

    // LIST: a walk of the in-memory map; no store request.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let max = max_keys.min(MAX_LIST_KEYS);
        if max == 0 {
            return Err(BlobError::InvalidArgument("a page must hold a key"));
        }
        let inner = self.lock();
        let from = match start_after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let mut matching = inner
            .registers
            .range::<str, _>((from, Bound::Unbounded))
            .map(|(k, (_, v))| (k.as_str(), v.len()))
            .take_while(|(k, _)| k.starts_with(prefix));
        let keys = matching
            .by_ref()
            .take(max)
            .inspect(|(k, len)| visit(k, stored_len(*len)))
            .count();
        Ok(ListPage {
            keys,
            truncated: matching.next().is_some(),
        })
    }

    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: Duration,
    ) -> BlobResult<Option<Watched>> {
        let deadline = Instant::now().checked_add(hold);
        let mut inner = self.lock();
        loop {
            let answer = inner.feed.since(prefix, after, max);
            let empty = matches!(&answer, Watched::Changes { events, .. } if events.is_empty());
            let left = deadline.map_or(Duration::ZERO, |d| {
                d.saturating_duration_since(Instant::now())
            });
            if after.is_none() || !empty || left.is_zero() {
                return Ok(Some(answer));
            }
            inner = self
                .changed
                .wait_timeout(inner, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_past_the_byte_bound_are_refused_and_change_nothing() {
        let state = MemState::new(10 + ENTRY_OVERHEAD);
        assert_eq!(
            state.create("k", b"123456789"),
            Ok(SwapOutcome::Applied(state_generation(&state, "k")))
        );
        assert_eq!(state.bytes(), 10 + ENTRY_OVERHEAD);
        let Ok(SwapOutcome::Applied(g)) =
            state.swap("k", state_generation(&state, "k"), b"12345678")
        else {
            panic!("a smaller value fits");
        };
        assert_eq!(state.bytes(), 9 + ENTRY_OVERHEAD);
        assert_eq!(state.create("j", b"1"), Err(BlobError::CapacityExceeded));
        assert_eq!(
            state.swap("k", g, b"1234567890"),
            Err(BlobError::CapacityExceeded)
        );
        assert_eq!(state.bytes(), 9 + ENTRY_OVERHEAD);
        assert!(state.delete("k", g).unwrap());
        assert_eq!(state.bytes(), 0);
    }

    #[test]
    fn values_are_listed_in_order_in_pages_of_bytes() {
        let state = MemState::new(1 << 20);
        for (k, v) in [("a/1", "xx"), ("a/2", "yyy"), ("a/3", "z"), ("b/1", "w")] {
            state.create(k, v.as_bytes()).unwrap();
        }
        let page = |after: Option<&str>, max: usize| {
            let mut seen = Vec::new();
            // LIST: a test's page of the in-memory map.
            let mut generations = Vec::new();
            let page = state
                .list_values("a/", after, max, &mut |k, g, v| {
                    generations.push((k.to_owned(), g));
                    seen.push(format!("{k}={}", String::from_utf8_lossy(v)));
                })
                .unwrap()
                .expect("served");
            for (k, g) in generations {
                assert_eq!(g, state_generation(&state, &k));
            }
            (seen, page.keys, page.truncated)
        };
        // Stops once the keys' and values' bytes reach the bound (5 for a/1,
        // 6 for a/2): a register over it still comes.
        assert_eq!(
            page(None, 6),
            (vec!["a/1=xx".into(), "a/2=yyy".into()], 2, true)
        );
        assert_eq!(page(None, 1), (vec!["a/1=xx".into()], 1, true));
        // Reaching the bound exactly ends the page too.
        assert_eq!(page(None, 11).1, 2);
        assert_eq!(page(None, 12).1, 3);
        assert_eq!(page(Some("a/2"), 100), (vec!["a/3=z".into()], 1, false));
        assert_eq!(page(None, 100).1, 3);
    }

    #[test]
    fn a_page_of_values_holds_at_most_a_listing_page_of_keys() {
        let state = MemState::new(16 << 20);
        for i in 0..=MAX_LIST_KEYS {
            state.create(&format!("e/{i:05}"), b"").unwrap();
        }
        let mut seen = 0_usize;
        // LIST: a test's page of the in-memory map.
        let page = state
            .list_values("e/", None, usize::MAX, &mut |_, _, _| seen += 1)
            .unwrap()
            .expect("served");
        assert_eq!(
            (seen, page.keys, page.truncated),
            (MAX_LIST_KEYS, MAX_LIST_KEYS, true)
        );
    }

    fn state_generation(state: &MemState, key: &str) -> u64 {
        let mut buf = [0u8; 16];
        state.read(key, &mut buf).unwrap().unwrap().generation
    }

    #[test]
    fn bad_arguments_are_refused_before_anything_changes() {
        let state = MemState::new(1 << 20);
        assert!(matches!(
            state.read("", &mut [0u8; 4]),
            Err(BlobError::InvalidArgument(_))
        ));
        assert!(matches!(
            state.create("k", &vec![0u8; MAX_REGISTER_VALUE + 1]),
            Err(BlobError::InvalidArgument(_))
        ));
        assert!(matches!(
            state.swap("k", ABSENT_GENERATION, &vec![0u8; MAX_REGISTER_VALUE + 1]),
            Err(BlobError::InvalidArgument(_))
        ));
        assert!(matches!(
            state.delete("", 1),
            Err(BlobError::InvalidArgument(_))
        ));
        assert!(matches!(
            // LIST: in memory, the case under test.
            state.list("p", None, 0, &mut |_, _| {}),
            Err(BlobError::InvalidArgument(_))
        ));
        state.create("k", b"four").unwrap();
        assert!(matches!(
            state.read("k", &mut [0u8; 3]),
            Err(BlobError::InvalidArgument(_))
        ));
        assert_eq!(state.bytes(), 5 + ENTRY_OVERHEAD);
    }

    #[test]
    fn a_cursor_before_the_prefix_starts_at_the_prefix() {
        let state = MemState::new(1 << 20);
        for key in ["a", "p/1", "p/2", "q"] {
            state.create(key, b"").unwrap();
        }
        let mut seen = Vec::new();
        let page = state
            // LIST: in memory, the case under test.
            .list("p/", Some("a"), 10, &mut |k, _| seen.push(k.to_owned()))
            .unwrap();
        assert_eq!(seen, ["p/1", "p/2"]);
        assert_eq!(
            page,
            ListPage {
                keys: 2,
                truncated: false
            }
        );
    }

    #[test]
    fn a_swap_from_absent_creates_and_a_conflict_names_what_is_held() {
        let state = MemState::new(1 << 20);
        let SwapOutcome::Applied(g) = state.swap("k", ABSENT_GENERATION, b"v").unwrap() else {
            panic!("absent swap creates");
        };
        assert_eq!(
            state.swap("k", ABSENT_GENERATION, b"w"),
            Ok(SwapOutcome::Conflict(Some(g)))
        );
        assert_eq!(state.create("k", b"w"), Ok(SwapOutcome::Conflict(Some(g))));
        assert_eq!(
            state.swap("j", 5, b"w"),
            Ok(SwapOutcome::Conflict(Some(ABSENT_GENERATION)))
        );
        assert!(!state.delete("j", 5).unwrap());
        assert!(!state.delete("k", g + 1).unwrap());
    }
}
