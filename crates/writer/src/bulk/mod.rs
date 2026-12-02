//! `_bulk` as stock OpenSearch answers it, streamed: the body read a slice
//! at a time inside the node's bulk budget, each slice's operations checked
//! as `BulkRequest.validate` checks them, given ids and shards, applied by
//! shard, and every item answered in request order.

mod action;
mod block;
mod budget;
mod ids;
mod ingest;
mod reader;
mod response;
mod run;
mod target;
mod update;
mod validate;

use std::io::Read;
use std::time::Duration;

use oss_rest::RestError;

pub use action::{Action, Defaults, Kind};
pub use block::WriteBlock;
pub use budget::{BulkBudget, Grant};
pub use ids::IdGenerator;
pub use ingest::{Ingest, IngestError};
pub use reader::{BodyReader, Op};
pub use response::{
    Item, ItemResult, doc_status, item_result, write as write_response, write_doc, write_open,
};
pub use run::{Bulk, IndexInfo};
pub use target::{GroupJob, Owner, Planned, Target};
pub use update::{Resolved, UpdateFailure, Updates};
pub use validate::MAX_ID_BYTES;

/// `serverless.write.bulk.slice_bytes`'s default: one node-log blob's worth.
pub const DEFAULT_SLICE_BYTES: usize = 8 << 20;

/// `serverless.write.bulk.max_wait`'s default.
pub const DEFAULT_MAX_WAIT: Duration = Duration::from_secs(120);

/// How a node streams bulk bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    /// How much of a body is parsed and applied at once.
    pub slice_bytes: usize,
    /// How long a slice waits for its share of the budget.
    pub max_wait: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            slice_bytes: DEFAULT_SLICE_BYTES,
            max_wait: DEFAULT_MAX_WAIT,
        }
    }
}

/// A bulk body that also holds the memory the request's answer grows to.
pub trait ChargedBody: Read {
    /// Holds `bytes` more for the items the request answers, beside what it
    /// already holds for them.
    ///
    /// # Errors
    ///
    /// The refusal of a memory pool that cannot hold them; the request ends.
    fn hold_more(&mut self, bytes: usize) -> Result<(), RestError>;
}

/// A body whose items are not charged: a caller with a small body of its
/// own, such as a single document's write.
struct Uncharged<'a>(&'a mut dyn Read);

impl Read for Uncharged<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl ChargedBody for Uncharged<'_> {
    fn hold_more(&mut self, _bytes: usize) -> Result<(), RestError> {
        Ok(())
    }
}

/// Reads `body` through `buffer`, a slice at a time, each slice granted
/// from `budget` before its bytes are read, and applies it to `bulk`. The
/// items it answers are not charged; [`stream_charged`] charges them.
///
/// # Errors
///
/// A body refused as the Java refuses it, a slice that waited past its
/// time for the budget (429), or the body's read failing.
pub fn stream<T: Target>(
    body: &mut dyn Read,
    buffer: &mut [u8],
    defaults: &Defaults,
    budget: &BulkBudget,
    config: StreamConfig,
    bulk: &mut Bulk<'_, T>,
) -> Result<(), RestError> {
    // An uncharged body never refuses a hold, so nothing is left unapplied.
    stream_charged(&mut Uncharged(body), buffer, defaults, budget, config, bulk).map(|_| ())
}

/// As [`stream`], and holds the bytes the items keep until the answer
/// through [`ChargedBody::hold_more`]: before each slice, the list grown by
/// the slice's operations; after it, the texts its items hold as well. A
/// slice's item texts (indices, ids, failures) are the only part held after
/// they are made.
///
/// A refused hold before anything applied ends the request with the
/// refusal, as a breaker refuses a request whole. One after a slice applied
/// stops applying and returns the rest as [`Unapplied`]: the answer then
/// lists what applied and fails each operation left, so a client retrying
/// the failed items writes nothing twice.
///
/// # Errors
///
/// As [`stream`], and the body's refusal to hold the first slice's items.
pub fn stream_charged<'d, T: Target>(
    body: &mut dyn ChargedBody,
    buffer: &mut [u8],
    defaults: &'d Defaults,
    budget: &BulkBudget,
    config: StreamConfig,
    bulk: &mut Bulk<'_, T>,
) -> Result<Option<Unapplied<'d>>, RestError> {
    let mut reader = BodyReader::new(defaults);
    let mut grant = budget.acquire(config.slice_bytes, config.max_wait)?;
    // The bytes held for the items so far; each hold adds what is missing.
    let mut held = 0usize;
    let mut hold = |body: &mut dyn ChargedBody, total: usize| -> Result<(), RestError> {
        if total > held {
            body.hold_more(total.saturating_sub(held))?;
            held = total;
        }
        Ok(())
    };
    let mut ended = false;
    loop {
        if !ended {
            let n = match body.read(buffer) {
                Ok(0) => 0,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(unreadable(&e)),
            };
            if n == 0 {
                reader.finish()?;
                ended = true;
            } else {
                reader.feed(buffer.get(..n).unwrap_or_default())?;
            }
        }
        if !ended && reader.held() < grant.bytes() {
            continue;
        }
        let ops = reader.take();
        if ops.is_empty() {
            break;
        }
        if let Err(error) = hold(body, bulk.items_bytes_with(ops.len())) {
            if !bulk.applied_any() {
                return Err(error);
            }
            return Ok(Some(Unapplied {
                reader,
                pending: ops,
                error,
                ended,
            }));
        }
        bulk.slice(&ops)?;
        drop(ops);
        if let Err(error) = hold(body, bulk.items_bytes()) {
            if ended {
                // Every operation applied: the answer is whole, and its
                // texts are freed once written.
                break;
            }
            return Ok(Some(Unapplied {
                reader,
                // ALLOC: none; an empty list.
                pending: Vec::new(),
                error,
                ended,
            }));
        }
        if ended {
            break;
        }
        // Back in line for the next slice, behind whoever waits.
        drop(grant);
        grant = budget.acquire(config.slice_bytes, config.max_wait)?;
    }
    drop(grant);
    Ok(None)
}

fn unreadable(e: &std::io::Error) -> RestError {
    // ALLOC: error path; one message.
    RestError::simple(400, format!("the bulk body could not be read: {e}"))
}

/// The operations a charged bulk did not apply once its body refused to
/// hold more items: those of the slice in hand and the rest of the body.
pub struct Unapplied<'d> {
    reader: BodyReader<'d>,
    pending: Vec<Op>,
    error: RestError,
    ended: bool,
}

impl Unapplied<'_> {
    /// The refusal each operation left fails with.
    pub fn error(&self) -> &RestError {
        &self.error
    }

    /// Writes a failed item, carrying the refusal, for each operation not
    /// applied, reading the rest of `body` a slice at a time; each item
    /// starts with a comma, to follow the applied ones. Nothing is held per
    /// item beyond the slice in hand.
    ///
    /// # Errors
    ///
    /// The rest of the body refused as the Java refuses it, a slice that
    /// waited past its time for the budget, or the body's or `out`'s
    /// failure. The answer has started, so the caller can only end it.
    pub fn write_rest(
        mut self,
        body: &mut dyn Read,
        buffer: &mut [u8],
        budget: &BulkBudget,
        config: StreamConfig,
        out: &mut dyn std::io::Write,
    ) -> Result<(), RestError> {
        let status = self.error.status();
        let error = self.error.as_exception().cloned().unwrap_or_else(|| {
            oss_rest::Exception::new(
                "circuit_breaking_exception",
                "the request could not be held",
            )
        });
        // ALLOC: error path; one message.
        let written = |e: std::io::Error| RestError::simple(500, e.to_string());
        let pending = std::mem::take(&mut self.pending);
        response::write_unapplied(out, &pending, status, &error).map_err(written)?;
        drop(pending);
        if self.ended {
            return Ok(());
        }
        let mut grant = budget.acquire(config.slice_bytes, config.max_wait)?;
        loop {
            let n = match body.read(buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(unreadable(&e)),
            };
            self.reader.feed(buffer.get(..n).unwrap_or_default())?;
            if self.reader.held() >= grant.bytes() {
                let ops = self.reader.take();
                response::write_unapplied(out, &ops, status, &error).map_err(written)?;
                drop(ops);
                drop(grant);
                grant = budget.acquire(config.slice_bytes, config.max_wait)?;
            }
        }
        self.reader.finish()?;
        let ops = self.reader.take();
        response::write_unapplied(out, &ops, status, &error).map_err(written)?;
        drop(grant);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_documented_ones() {
        assert_eq!(DEFAULT_SLICE_BYTES, 8 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_WAIT, Duration::from_secs(120));
        let c = StreamConfig::default();
        assert_eq!(
            (c.slice_bytes, c.max_wait),
            (DEFAULT_SLICE_BYTES, DEFAULT_MAX_WAIT)
        );
    }
}
