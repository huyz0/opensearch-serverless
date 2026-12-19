//! The state store seam ([ADR 0900]): the register operations the roles
//! rely on, as a trait a backend that is not an object store can implement.
//!
//! [`StateStore`] carries the guarantees [ADR 0007] gives registers and
//! nothing about how a backend keeps them: of racing writes from one
//! generation at most one applies, a generation is never reused across a
//! delete and a re-create, and a listing walks keys in byte order.
//! [`BlobState`] adapts any [`crate::BlobStore`] one call to one call;
//! [`MemState`] keeps registers in memory for tests and simulation.
//! [`conformance`] checks a backend against these guarantees, and
//! [`MeteredState`] counts any backend's calls by kind.
//!
//! [ADR 0900]: ../../../../docs/adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md
//! [ADR 0007]: ../../../../docs/adr/0007-registers.md

mod blob;
#[cfg(feature = "conformance")]
pub mod conformance;
mod feed;
mod mem;
mod metered;
pub mod shaped;

pub use blob::BlobState;
pub use feed::{MAX_WATCH_EVENTS, WatchEvent, Watched};
pub use mem::{ENTRY_OVERHEAD, MEM_FEED_EVENTS, MemState};
pub use metered::{MeteredState, StateCounts, StateOp};

use crate::error::BlobResult;
use crate::register::{MAX_REGISTER_VALUE, RegisterRead, SwapOutcome};
use crate::store::ListPage;

/// A store of registers: small values written only by compare-and-swap on
/// a generation, plus one bounded listing.
///
/// [`crate::register::ABSENT_GENERATION`] names a register that does not
/// exist. A [`SwapOutcome::Conflict`] is never retried for the caller.
///
/// **An `Err` from a write is ambiguous:** the write may have applied (a
/// lost response on S3, a leader change on a consensus backend). The caller
/// reads before deciding again, as with `Conflict(None)`. A backend may
/// know some errors are definite (an argument or capacity refusal checked
/// before anything changed); callers may still treat them as ambiguous.
///
/// **Generations** increase with each swap of a register. A register
/// created after a delete starts at a generation no earlier version had;
/// the object-store and in-memory backends draw it at random from 2^62
/// values, so this holds with overwhelming probability, not by
/// construction.
pub trait StateStore: Send + Sync {
    /// The longest value this backend holds in one register. Callers keep
    /// larger records out of registers or split them.
    fn max_value(&self) -> usize {
        MAX_REGISTER_VALUE
    }

    /// Reads the register at `key` into the front of `buf`: its generation
    /// and value length, or `None` when there is none. A value that does
    /// not fit `buf` is [`crate::BlobError::InvalidArgument`].
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>>;

    /// Replaces the value with `value` if the register holds generation
    /// `expected` ([`crate::register::ABSENT_GENERATION`] for none), moving
    /// it to a new generation. Of racing swaps from one generation, at most
    /// one applies.
    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome>;

    /// Creates the register with `value` if there is none, at a generation
    /// no earlier version of `key` had.
    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome>;

    /// Deletes the register if it holds generation `expected`; `false` when
    /// it held another or none.
    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool>;

    /// Visits up to `max_keys` keys starting with `prefix`, in byte order,
    /// after `start_after` if given, with each register's stored length:
    /// its 8-byte generation plus its value, as an object store lists it.
    /// A page is consistent for each key but is not a snapshot, as on S3.
    /// `visit` must not call back into the store.
    // LIST: the seam's one listing, a single bounded page; each caller
    // carries its own justification.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage>;

    /// Visits the registers whose key starts with `prefix`, in byte order,
    /// after `start_after` if given, with each one's generation and value,
    /// until the keys and values visited reach `max_bytes` or the page holds
    /// [`crate::store::MAX_LIST_KEYS`] registers (one register is visited
    /// whenever one is left): `Ok(None)`, the default, when the backend
    /// does not serve it. An object store does not: it would be a LIST and
    /// a GET a key, so callers read register by register there instead.
    /// `visit` must not call back into the store.
    ///
    /// # Errors
    ///
    /// The backend's.
    // LIST: a listing with values, served only where it costs one call.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        let _ = (prefix, start_after, max_bytes, visit);
        Ok(None)
    }

    /// The generation `key` holds, [`crate::register::ABSENT_GENERATION`] for none. The
    /// default reads the value; a backend that can tell the generation
    /// alone overrides it.
    ///
    /// # Errors
    ///
    /// The backend's.
    fn generation(&self, key: &str) -> BlobResult<u64> {
        shaped::generation_by_read(self, key)
    }

    /// Whether [`StateStore::put`] and [`StateStore::remove`] are one call
    /// of the backend's own rather than the register steps of the
    /// defaults, so a wrapper counting calls knows which to count.
    fn shaped_writes_are_native(&self) -> bool {
        false
    }

    /// Writes `value` at `key` whatever the register holds, as an
    /// object-store PUT: for a value no protocol fences, such as a marker
    /// found by listing. **A value written this way is only listed and
    /// removed, never read**: on an object store it is a plain object, not
    /// a register. The default creates, else swaps from the generation it
    /// meets, at most 8 times; an object store overrides it with its own
    /// PUT, so the request stays one.
    ///
    /// # Errors
    ///
    /// The backend's, and [`crate::BlobError::Protocol`] when racing writers kept
    /// moving the register.
    fn put(&self, key: &str, value: &[u8]) -> BlobResult<()> {
        shaped::put_by_registers(self, key, value)
    }

    /// Removes the register at `key` whatever generation it holds; none
    /// is success, as an object-store DELETE. The default deletes from the
    /// generation it reads, at most 8 times; an object store overrides it
    /// with its own DELETE.
    ///
    /// # Errors
    ///
    /// The backend's, and [`crate::BlobError::Protocol`] when racing writers kept
    /// moving the register.
    fn remove(&self, key: &str) -> BlobResult<()> {
        shaped::remove_by_registers(self, key)
    }

    /// The changes to registers under `prefix` after `after`, at most
    /// `max`: at once when there are some, else once one lands or `hold`
    /// has passed. `after: None` answers the head token at once, with no
    /// events. `Ok(None)` (the default) means the backend keeps no feed,
    /// as an object store: callers poll what they cache instead. See
    /// [`Watched`] for what an answer covers.
    ///
    /// # Errors
    ///
    /// The backend's.
    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: std::time::Duration,
    ) -> BlobResult<Option<Watched>> {
        let _ = (prefix, after, max, hold);
        Ok(None)
    }
}
