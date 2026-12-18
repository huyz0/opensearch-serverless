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
mod mem;
mod metered;

pub use blob::BlobState;
pub use mem::{ENTRY_OVERHEAD, MemState};
pub use metered::{MeteredState, StateCounts, StateOp};

use crate::error::{BlobError, BlobResult};
use crate::register::{ABSENT_GENERATION, MAX_REGISTER_VALUE, RegisterRead, SwapOutcome};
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

    /// Writes `value` at `key` whatever the register holds, as an
    /// object-store PUT: for a value no protocol fences (a marker found by
    /// listing). The default creates, else swaps from the generation it
    /// meets, a few times; an object store overrides it with its own PUT so
    /// the requests stay one.
    ///
    /// # Errors
    ///
    /// The backend's, and [`BlobError::Protocol`] when racing writers kept
    /// moving the register.
    fn put(&self, key: &str, value: &[u8]) -> BlobResult<()> {
        let mut seen = None;
        for _ in 0..SHAPED_ATTEMPTS {
            let from = match seen.take() {
                Some(generation) => generation,
                None => generation_of(self, key)?,
            };
            let outcome = if from == ABSENT_GENERATION {
                self.create(key, value)?
            } else {
                self.swap(key, from, value)?
            };
            match outcome {
                SwapOutcome::Applied(_) => return Ok(()),
                SwapOutcome::Conflict(held) => seen = held,
            }
        }
        Err(BlobError::Protocol(
            "register kept moving under an unconditional write",
        ))
    }

    /// Removes the register at `key` whatever generation it holds; none
    /// is success, as an object-store DELETE. The default deletes from the
    /// generation it reads, a few times; an object store overrides it with
    /// its own DELETE.
    ///
    /// # Errors
    ///
    /// The backend's, and [`BlobError::Protocol`] when racing writers kept
    /// moving the register.
    fn remove(&self, key: &str) -> BlobResult<()> {
        for _ in 0..SHAPED_ATTEMPTS {
            let held = generation_of(self, key)?;
            if held == ABSENT_GENERATION || self.delete(key, held)? {
                return Ok(());
            }
        }
        Err(BlobError::Protocol(
            "register kept moving under an unconditional delete",
        ))
    }
}

/// How often [`StateStore::put`] and [`StateStore::remove`] retry a
/// register that moved under them.
const SHAPED_ATTEMPTS: usize = 8;

/// The generation `key` holds, [`ABSENT_GENERATION`] for none: a read into
/// a small buffer, and into one of the backend's largest value only when
/// the value does not fit it.
fn generation_of<S: StateStore + ?Sized>(state: &S, key: &str) -> BlobResult<u64> {
    let mut small = [0u8; 4096];
    match state.read(key, &mut small) {
        Ok(read) => Ok(read.map_or(ABSENT_GENERATION, |r| r.generation)),
        Err(BlobError::InvalidArgument(_)) => {
            // ALLOC: one buffer of the backend's largest value, only for a
            // value over 4 KiB, which the callers of the default write
            // rarely meet (markers are empty).
            let mut large = vec![0u8; state.max_value()];
            Ok(state
                .read(key, &mut large)?
                .map_or(ABSENT_GENERATION, |r| r.generation))
        }
        Err(e) => Err(e),
    }
}
