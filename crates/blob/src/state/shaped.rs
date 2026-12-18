//! The object-store shaped writes of [`StateStore`], [`StateStore::put`]
//! and [`StateStore::remove`], done with register steps for a backend that
//! has no PUT or DELETE of its own. A wrapper that overrides them (a
//! meter) calls these with itself, so each step goes through it.

use super::StateStore;
use crate::error::{BlobError, BlobResult};
use crate::register::{ABSENT_GENERATION, SwapOutcome};

/// How often a shaped write retries a register that moved under it.
pub const ATTEMPTS: usize = 8;

/// The value bytes a generation read first tries: markers are empty and
/// most catalog records fit.
const SMALL_READ: usize = 4096;

/// [`StateStore::generation`] by reading the value: into a small buffer,
/// and into one of the backend's largest value only when the value does
/// not fit it.
///
/// # Errors
///
/// The backend's.
pub fn generation_by_read<S: StateStore + ?Sized>(state: &S, key: &str) -> BlobResult<u64> {
    let mut small = [0u8; SMALL_READ];
    match state.read(key, &mut small) {
        Ok(read) => Ok(read.map_or(ABSENT_GENERATION, |r| r.generation)),
        Err(BlobError::InvalidArgument(_)) if state.max_value() > SMALL_READ => {
            // ALLOC: one buffer of the backend's largest value, only for a
            // value over 4 KiB on a backend that cannot tell a generation
            // alone; markers never take it.
            let mut large = vec![0u8; state.max_value()];
            Ok(state
                .read(key, &mut large)?
                .map_or(ABSENT_GENERATION, |r| r.generation))
        }
        Err(e) => Err(e),
    }
}

/// [`StateStore::put`] by register steps: create when absent, else swap
/// from the generation met, reusing a generation a conflict names.
///
/// # Errors
///
/// The backend's, and [`BlobError::Protocol`] after [`ATTEMPTS`] moves.
pub fn put_by_registers<S: StateStore + ?Sized>(
    state: &S,
    key: &str,
    value: &[u8],
) -> BlobResult<()> {
    let mut seen = None;
    for _ in 0..ATTEMPTS {
        let from = match seen.take() {
            Some(generation) => generation,
            None => state.generation(key)?,
        };
        let outcome = if from == ABSENT_GENERATION {
            state.create(key, value)?
        } else {
            state.swap(key, from, value)?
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

/// [`StateStore::remove`] by register steps: delete from the generation
/// read until it applies or none is left.
///
/// # Errors
///
/// The backend's, and [`BlobError::Protocol`] after [`ATTEMPTS`] moves.
pub fn remove_by_registers<S: StateStore + ?Sized>(state: &S, key: &str) -> BlobResult<()> {
    for _ in 0..ATTEMPTS {
        let held = state.generation(key)?;
        if held == ABSENT_GENERATION || state.delete(key, held)? {
            return Ok(());
        }
    }
    Err(BlobError::Protocol(
        "register kept moving under an unconditional delete",
    ))
}
