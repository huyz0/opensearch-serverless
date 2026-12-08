//! Fresh lookups and coalesced cold loads over the node cache.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use oss_mem::{Pool, Reservation};
use oss_reader::ltr::models::ResolveError;

use super::{DEFAULT, Entry, Key, Loaded, State, StoreModels, Which};

const MAX_FLIGHTS: usize = 128;

pub(super) struct Flight {
    result: OnceLock<Result<Loaded, ResolveError>>,
    cleared: AtomicBool,
    _memory: Reservation,
}

impl Flight {
    pub(super) fn invalidate(&self) {
        self.cleared.store(true, Ordering::Relaxed);
    }

    fn is_cleared(&self) -> bool {
        self.cleared.load(Ordering::Relaxed)
    }
}

impl StoreModels {
    pub(super) fn lookup(
        &self,
        which: Which,
        store: Option<&str>,
        name: &str,
    ) -> Result<Loaded, ResolveError> {
        let store = store.unwrap_or(DEFAULT);
        // ALLOC: one lookup key, bounded by the parsed query.
        let key = (which, store.to_owned(), name.to_owned());
        let (flight, joined, stale) = {
            let mut state = self.lock();
            let tick = state.tick.saturating_add(1);
            if let Some(entry) = state.entries.get_mut(&key)
                && entry.checked.elapsed() < self.cache.ttl
            {
                entry.used = tick;
                let found = entry.resolved.clone();
                state.tick = tick;
                state.hits[which.slot()] = state.hits[which.slot()].saturating_add(1);
                return Ok(found);
            }
            let stale = state.entries.get(&key).map(|e| e.version);
            if let Some(flight) = state.flights.get(&key) {
                if flight.is_cleared() {
                    return Err(ResolveError::TooBig(
                        "LTR cache cleared while a load is still in progress".into(),
                    ));
                }
                (Arc::clone(flight), true, stale)
            } else {
                if state.flights.len() >= MAX_FLIGHTS {
                    return Err(ResolveError::TooBig(
                        "too many concurrent LTR cache loads".into(),
                    ));
                }
                let bytes = 512usize
                    .saturating_add(store.len())
                    .saturating_add(name.len());
                let memory = self
                    .budget
                    .try_reserve(Pool::OpenIndexes, bytes)
                    .map_err(|e| ResolveError::TooBig(e.to_string()))?;
                // ALLOC: one flight and owned map key, reserved above.
                let flight = Arc::new(Flight {
                    result: OnceLock::new(),
                    cleared: AtomicBool::new(false),
                    _memory: memory,
                });
                state.flights.insert(key.clone(), Arc::clone(&flight));
                (flight, false, stale)
            }
        };
        let result = flight
            .result
            .get_or_init(|| self.refresh(&key, stale, &flight))
            .clone();
        let mut state = self.lock();
        if state
            .flights
            .get(&key)
            .is_some_and(|f| Arc::ptr_eq(f, &flight))
        {
            state.flights.remove(&key);
        }
        if joined && result.is_ok() {
            state.hits[which.slot()] = state.hits[which.slot()].saturating_add(1);
        }
        result
    }

    fn refresh(
        &self,
        key: &Key,
        stale: Option<i64>,
        flight: &Flight,
    ) -> Result<Loaded, ResolveError> {
        let (which, store, name) = key;
        if let Some(version) = stale {
            // Read the marker once when the cached version may still be current.
            let set = self.set(store, *which)?;
            let _read = self
                .budget
                .try_reserve(Pool::OpenIndexes, self.cache.buffer_bytes)
                .map_err(|e| ResolveError::TooBig(e.to_string()))?;
            // ALLOC: one marker buffer, reserved above.
            let mut marker = vec![0u8; self.cache.buffer_bytes];
            let now = set
                .version(&mut marker)
                .map_err(|e| ResolveError::Failed(e.to_string()))?;
            if now == version {
                let mut state = self.lock();
                if let Some(entry) = state.entries.get_mut(key) {
                    entry.checked = Instant::now();
                    if let Some(found) = touch(&mut state, key) {
                        return Ok(found);
                    }
                }
            }
        }
        let (resolved, version, bytes) = self.load(*which, store, name)?;
        let mut state = self.lock();
        state.misses[which.slot()] = state.misses[which.slot()].saturating_add(1);
        if flight.is_cleared() {
            return Ok(resolved);
        }
        if let Some(old) = state.entries.remove(key) {
            state.held = state.held.saturating_sub(old.bytes);
        }
        while state.held.saturating_add(bytes) > self.cache.bytes {
            let Some((oldest, _)) = state.entries.iter().min_by_key(|(_, e)| e.used) else {
                break;
            };
            // ALLOC: one existing cache key while removing the entry.
            let oldest = oldest.clone();
            if let Some(gone) = state.entries.remove(&oldest) {
                state.held = state.held.saturating_sub(gone.bytes);
                state.evictions[oldest.0.slot()] =
                    state.evictions[oldest.0.slot()].saturating_add(1);
            }
        }
        state.tick = state.tick.saturating_add(1);
        let tick = state.tick;
        state.held = state.held.saturating_add(bytes);
        // ALLOC: the cache key, charged to the loaded entry's reservation.
        state.entries.insert(
            key.clone(),
            Entry {
                resolved: resolved.clone(),
                version,
                checked: Instant::now(),
                used: tick,
                bytes,
            },
        );
        Ok(resolved)
    }
}

fn touch(state: &mut State, key: &Key) -> Option<Loaded> {
    let entry = state.entries.get_mut(key)?;
    state.tick = state.tick.saturating_add(1);
    entry.used = state.tick;
    state.hits[key.0.slot()] = state.hits[key.0.slot()].saturating_add(1);
    Some(entry.resolved.clone())
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use oss_blob::emulator::hold::Release;
    use oss_blob::{BlobStore, Emulator, S3Op};
    use oss_mem::{BudgetConfig, MemoryBudget};

    use super::super::ModelCache;
    use super::*;

    fn cache_and_store() -> (StoreModels, Arc<Emulator>) {
        let store = Arc::new(Emulator::new(1 << 20, 13));
        let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
        let budget = MemoryBudget::new(
            &BudgetConfig::new(64 << 20)
                .with_pool(Pool::OpenIndexes, 64 << 20)
                .expect("fits"),
        );
        let cache = StoreModels::new(
            &blobs,
            "",
            ModelCache {
                buffer_bytes: 1 << 16,
                max_window: 20,
                ttl: Duration::from_secs(1),
                bytes: 1 << 20,
            },
            budget,
        );
        (cache, store)
    }

    #[test]
    fn the_active_flight_limit_refuses_a_new_key_before_s3() {
        let (cache, store) = cache_and_store();
        // ALLOC: one synthetic pending record, shared by all test keys.
        let pending = Arc::new(Flight {
            result: OnceLock::new(),
            cleared: AtomicBool::new(false),
            _memory: cache
                .budget
                .try_reserve(Pool::OpenIndexes, 0)
                .expect("fits"),
        });
        {
            let mut state = cache.lock();
            for i in 0..MAX_FLIGHTS {
                // ALLOC: MAX_FLIGHTS short keys in the test cache.
                state.flights.insert(
                    (Which::Model, DEFAULT.to_owned(), i.to_string()),
                    Arc::clone(&pending),
                );
            }
        }
        assert!(matches!(
            cache.lookup(Which::Model, None, "extra"),
            Err(ResolveError::TooBig(_))
        ));
        assert_eq!(store.meter().count(S3Op::Get), 0);
    }

    #[test]
    fn followers_share_a_failed_load_and_later_requests_try_again() {
        let (cache, store) = cache_and_store();
        let key = (Which::Model, DEFAULT.to_owned(), "m".to_owned());
        let hold = store.hold_next(S3Op::Get, 1).remove(0);
        thread::scope(|scope| {
            let look = || cache.lookup(Which::Model, None, "m").err();
            let first = scope.spawn(look);
            assert!(hold.wait_arrived(Duration::from_secs(3)));
            let follower = scope.spawn(look);
            let start = Instant::now();
            let joined = loop {
                if cache
                    .lock()
                    .flights
                    .get(&key)
                    .is_some_and(|f| Arc::strong_count(f) == 3)
                {
                    break true;
                }
                if start.elapsed() >= Duration::from_secs(3) {
                    break false;
                }
                thread::yield_now();
            };
            hold.release(Release::Fail);
            assert!(joined, "follower must join the held flight");
            let failed = first.join().expect("joined");
            assert!(matches!(failed, Some(ResolveError::Failed(_))));
            assert_eq!(follower.join().expect("joined"), failed);
        });
        assert_eq!(store.meter().count(S3Op::Get), 1);
        assert!(matches!(
            cache.lookup(Which::Model, None, "m"),
            Err(ResolveError::NotFound(_))
        ));
        assert_eq!(store.meter().count(S3Op::Get), 2);
    }
}
