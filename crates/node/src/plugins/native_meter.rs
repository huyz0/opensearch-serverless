//! Native libraries' host allocations charged to the `Extensions` pool
//! (docs/specs/plugin-system AC-31), and the declared working set reserved at
//! load.

use std::sync::Mutex;

use oss_ext_native::hostfns::Meter;
use oss_mem::{MemoryBudget, Pool, Reservation};

/// One library's share of the `Extensions` pool, grown and shrunk by its
/// host allocations.
pub(super) struct PoolMeter {
    held: Mutex<Reservation>,
}

impl PoolMeter {
    /// A meter charging `budget`'s `Extensions` pool, or none when the pool
    /// is 0: the library is then bounded by its own ceiling alone.
    pub(super) fn new(budget: &MemoryBudget) -> Option<Self> {
        if budget.limit(Pool::Extensions) == 0 {
            return None;
        }
        let held = budget.try_reserve(Pool::Extensions, 0).ok()?;
        Some(Self {
            held: Mutex::new(held),
        })
    }
}

impl Meter for PoolMeter {
    fn take(&self, bytes: u64) -> bool {
        let Ok(bytes) = usize::try_from(bytes) else {
            return false;
        };
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_grow(bytes)
            .is_ok()
    }

    fn give(&self, bytes: u64) {
        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shrink(bytes);
    }
}

/// Reserves a library's declared `memory_bytes` from the `Extensions` pool
/// for its life; none declared reserves nothing, and so does a pool of 0.
///
/// # Errors
///
/// The reason the registry shows when the pool cannot hold it.
pub(super) fn working_set(
    budget: &MemoryBudget,
    declared: Option<u64>,
) -> Result<Option<Reservation>, &'static str> {
    let Some(bytes) = declared.filter(|_| budget.limit(Pool::Extensions) > 0) else {
        return Ok(None);
    };
    let bytes = usize::try_from(bytes).map_err(|_| "declares more memory_bytes than the pool")?;
    budget
        .try_reserve(Pool::Extensions, bytes)
        .map(Some)
        .map_err(|_| "the Extensions pool cannot hold its declared memory_bytes")
}

#[cfg(test)]
mod tests {
    use oss_ext_native::hostfns::Meter;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    use super::{PoolMeter, working_set};

    fn budget(extensions: usize) -> MemoryBudget {
        let config = BudgetConfig::new(64 << 20)
            .with_pool(Pool::Extensions, extensions)
            .expect("fits");
        MemoryBudget::new(&config)
    }

    #[test]
    fn a_meter_grows_and_shrinks_the_pool_and_refuses_past_it() {
        let b = budget(100);
        let m = PoolMeter::new(&b).expect("a pool");
        assert!(m.take(60));
        assert_eq!(b.in_use(Pool::Extensions), 60);
        assert!(!m.take(41));
        assert_eq!(b.in_use(Pool::Extensions), 60);
        assert!(!m.take(u64::MAX));
        m.give(60);
        assert_eq!(b.in_use(Pool::Extensions), 0);
        m.give(u64::MAX);
        assert_eq!(b.in_use(Pool::Extensions), 0);
    }

    #[test]
    fn a_pool_of_zero_meters_nothing_and_reserves_nothing() {
        let b = budget(0);
        assert!(PoolMeter::new(&b).is_none());
        assert!(working_set(&b, Some(1 << 20)).expect("loads").is_none());
    }

    #[test]
    fn the_declared_working_set_is_held_for_life_or_refuses_the_library() {
        let b = budget(1000);
        assert!(working_set(&b, None).expect("none declared").is_none());
        let held = working_set(&b, Some(600)).expect("fits");
        assert_eq!(b.in_use(Pool::Extensions), 600);
        assert_eq!(
            working_set(&b, Some(401)).unwrap_err(),
            "the Extensions pool cannot hold its declared memory_bytes"
        );
        drop(held);
        assert_eq!(b.in_use(Pool::Extensions), 0);
    }
}
