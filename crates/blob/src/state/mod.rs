//! The state store seam ([ADR 0136]): the register operations the roles
//! rely on, as a trait a backend that is not an object store can implement.
//!
//! [`StateStore`] carries the guarantees [ADR 0007] gives registers and
//! nothing about how a backend keeps them: of racing writes from one
//! generation at most one applies, a generation is never reused across a
//! delete and a re-create, and a listing walks keys in byte order.
//! [`BlobState`] adapts any [`crate::BlobStore`] one call to one call;
//! [`MemState`] keeps registers in memory for tests and simulation.
//! [`conformance`] checks a backend against these guarantees.
//!
//! [ADR 0136]: ../../../../docs/adr/0136-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md
//! [ADR 0007]: ../../../../docs/adr/0007-registers.md

mod blob;
#[cfg(feature = "conformance")]
pub mod conformance;
mod mem;

pub use blob::BlobState;
pub use mem::MemState;

use crate::error::BlobResult;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::ListPage;

/// A store of registers: small values written only by compare-and-swap on
/// a generation, plus one bounded listing.
///
/// Every method returns at once with the backend's answer; none retries a
/// conflict. [`crate::register::ABSENT_GENERATION`] names a register that
/// does not exist.
pub trait StateStore: Send + Sync {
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
    /// after `start_after` if given. `visit` must not call back into the
    /// store.
    // LIST: the seam's one listing, a single bounded page; each caller
    // carries its own justification.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage>;
}
