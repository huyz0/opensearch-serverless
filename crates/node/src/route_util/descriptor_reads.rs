//! Runs a bounded round of descriptor GETs with pooled buffers.

use std::sync::{Mutex, PoisonError};

use oss_mem::{BufferPool, MemoryBudget, Pool, Reservation};
use oss_meta::{DescriptorStore, MetaError, Target};
use oss_rest::{Exception, RestError};

const MAX_READERS: usize = 4;
const BREAKER_LABEL: &str = "<http_request>";

type Outcome<T> = Option<Result<T, RestError>>;
type Slot<T> = Mutex<Option<Outcome<T>>>;

pub(crate) fn reserve(budget: &MemoryBudget, bytes: usize) -> Result<Reservation, RestError> {
    budget
        .try_reserve(Pool::RequestBodies, bytes)
        .map_err(|error| RestError::circuit_breaking(&error, BREAKER_LABEL))
}

/// A worker holds one fixed register buffer and this much decoding headroom.
pub(crate) struct ReadBudget<'a> {
    pub(crate) budget: &'a MemoryBudget,
    pub(crate) buffer_bytes: usize,
    pub(crate) decode_headroom: usize,
}

const READ_BATCH: usize = 16;

/// Reads with bounded parallel GETs and applies their results in input order.
/// A terminal error stops the request before another batch can start.
pub(crate) fn visit_ordered<T: Send>(
    store: &DescriptorStore,
    names: &[&str],
    limits: ReadBudget<'_>,
    failure: impl Fn(MetaError) -> RestError + Sync,
    read: impl Fn(Target<'_>) -> Result<T, RestError> + Sync,
    visit: impl FnMut(&str, T) -> Result<(), RestError>,
) -> Result<(), RestError> {
    visit_ordered_with_key(
        store,
        names,
        limits,
        failure,
        |_, target| read(target),
        visit,
    )
}

/// Runs the same bounded reads when the projection needs the lookup key.
///
/// # Errors
///
/// A failed storage read, admission, projection or ordered visit.
pub(crate) fn visit_ordered_with_key<T: Send>(
    store: &DescriptorStore,
    names: &[&str],
    limits: ReadBudget<'_>,
    failure: impl Fn(MetaError) -> RestError + Sync,
    read: impl Fn(&str, Target<'_>) -> Result<T, RestError> + Sync,
    mut visit: impl FnMut(&str, T) -> Result<(), RestError>,
) -> Result<(), RestError> {
    if names.is_empty() {
        return Ok(());
    }
    let ReadBudget {
        budget,
        buffer_bytes,
        decode_headroom,
    } = limits;
    let bytes_per_read = size_of::<Slot<T>>().saturating_add(size_of::<Outcome<T>>());
    let _bookkeeping = reserve(
        budget,
        names.len().min(READ_BATCH).saturating_mul(bytes_per_read),
    )?;
    let free = budget
        .limit(Pool::RequestBodies)
        .saturating_sub(budget.in_use(Pool::RequestBodies));
    let lane = buffer_bytes.saturating_add(decode_headroom).max(1);
    let forecast = free.checked_div(lane).unwrap_or(0);
    // A mapping may grow to the register limit after LIST. Keep scratch for
    // one full decode even when the listing showed only small records.
    let mapping_scratch = buffer_bytes.saturating_mul(3).saturating_add(256 << 10);
    let growth_fit = free
        .saturating_sub(mapping_scratch)
        .checked_div(buffer_bytes)
        .unwrap_or(0);
    let readers = forecast
        .min(growth_fit)
        .clamp(1, MAX_READERS.min(names.len()));
    let buffers = BufferPool::new(budget, Pool::RequestBodies, buffer_bytes, readers)
        .map_err(|error| RestError::circuit_breaking(&error, BREAKER_LABEL))?;
    // The GETs overlap. Decode one value at a time within the shared reserve.
    let decode = Mutex::new(());
    for batch in names.chunks(READ_BATCH) {
        let results = oss_meta::fan_out(readers, batch, |name| {
            let mut buffer = buffers
                .try_checkout()
                .map_err(|error| RestError::circuit_breaking(&error, BREAKER_LABEL))?;
            let mut scratch = None;
            let mut decode_turn = None;
            let record = store.resolve_admitted(
                name,
                &mut buffer,
                |bytes| {
                    decode_turn = Some(decode.lock().unwrap_or_else(PoisonError::into_inner));
                    scratch = Some(reserve(budget, bytes)?);
                    Ok(())
                },
                &failure,
            )?;
            let result = read(name, record.target);
            drop(scratch);
            drop(decode_turn);
            result
        });
        for (name, answer) in batch.iter().zip(results) {
            let result = answer.unwrap_or_else(|| {
                Err(RestError::exception(
                    500,
                    Exception::new("exception", "a descriptor reader failed"),
                ))
            });
            visit(name, result?)?;
        }
    }
    Ok(())
}
