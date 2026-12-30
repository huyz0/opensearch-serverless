//! `_bulk` as stock OpenSearch answers it, streamed: the body read a slice
//! at a time inside the node's bulk budget, each slice's operations checked
//! as `BulkRequest.validate` checks them, given ids and shards, applied by
//! shard, and every item answered in request order.

mod action;
mod block;
mod budget;
mod ids;
mod info;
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
pub use block::{FOLLOWER_KEY, WriteBlock};
pub use budget::{BulkBudget, Grant};
pub use ids::IdGenerator;
pub use info::{IndexGate, IndexMergePolicy};
pub use ingest::{Ingest, IngestError};
pub use reader::{BodyReader, Op};
pub use response::{
    Item, ItemResult, doc_status, item_result, write as write_response, write_doc, write_open,
};
pub use run::lookup::{STORE_UNAVAILABLE, lookup_status, lookup_unavailable};
pub use run::{Bulk, IndexInfo};
pub use target::{GroupJob, Owner, Planned, Purpose, Target};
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
/// the slice's operations; after it, the texts its items hold and the index
/// lookups it remembered as well. A slice's item texts (indices, ids,
/// failures) and the indexes it named first are the only parts held after
/// they are made, each bounded by the slice's operations.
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
    // A refused hold for a slice's texts, after that slice applied: the
    // operations that follow, if any, are not applied.
    let mut refused: Option<RestError> = None;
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
            if ended {
                break;
            }
            continue;
        }
        if let Some(error) = refused.take() {
            return Ok(Some(Unapplied::new(reader, ops, error, Some(grant), ended)));
        }
        if let Err(error) = hold(body, bulk.items_bytes_with(ops.len())) {
            if !bulk.applied_any() {
                return Err(error);
            }
            return Ok(Some(Unapplied::new(reader, ops, error, Some(grant), ended)));
        }
        bulk.slice(&ops)?;
        drop(ops);
        if let Err(error) = hold(body, bulk.items_bytes()) {
            // Read on with the same grant: only an operation that follows
            // makes the answer a partial one.
            refused = Some(error);
        }
        if ended {
            break;
        }
        if refused.is_none() {
            // Back in line for the next slice, behind whoever waits.
            drop(grant);
            grant = match budget.acquire(config.slice_bytes, config.max_wait) {
                Ok(next) => next,
                Err(error) => {
                    return Ok(Some(Unapplied::new(
                        reader,
                        // ALLOC: none; an empty list.
                        Vec::new(),
                        error,
                        None,
                        ended,
                    )));
                }
            };
        }
    }
    drop(grant);
    Ok(None)
}

fn unreadable(e: &std::io::Error) -> RestError {
    // ALLOC: error path; one message.
    RestError::simple(400, format!("the bulk body could not be read: {e}"))
}

/// The operations a charged bulk did not apply once its body refused to
/// hold more items, or a later slice waited past its time for the budget:
/// those of the slice in hand and the rest of the body. Writing them never
/// waits for the budget once the answer has started: the rest is written as
/// each read is parsed, holding no slice.
pub struct Unapplied<'d> {
    reader: BodyReader<'d>,
    pending: Vec<Op>,
    error: RestError,
    /// The grant the slice in hand held; none when the next one was not
    /// granted. Given back once that slice is written.
    grant: Option<Grant>,
    ended: bool,
}

impl<'d> Unapplied<'d> {
    fn new(
        reader: BodyReader<'d>,
        pending: Vec<Op>,
        error: RestError,
        grant: Option<Grant>,
        ended: bool,
    ) -> Self {
        Self {
            reader,
            pending,
            error,
            grant,
            ended,
        }
    }

    /// The refusal each operation left fails with.
    pub fn error(&self) -> &RestError {
        &self.error
    }

    /// Writes a failed item, carrying the refusal, for each operation not
    /// applied, reading the rest of `body` and writing each read's
    /// operations as they are parsed; each item starts with a comma, to
    /// follow the applied ones. Nothing waits.
    ///
    /// The answer has started, so a rest the Java would refuse (a malformed
    /// line) or a body that fails to read ends the list with one failed item
    /// carrying that error, after the operations read before it: the answer
    /// stays whole JSON and lists every operation it read.
    ///
    /// # Errors
    ///
    /// `out`'s failure.
    pub fn write_rest(
        mut self,
        body: &mut dyn Read,
        buffer: &mut [u8],
        out: &mut dyn std::io::Write,
    ) -> std::io::Result<()> {
        let status = self.error.status();
        let error = exception_of(
            &self.error,
            "circuit_breaking_exception",
            "the request could not be held",
        );
        let pending = std::mem::take(&mut self.pending);
        response::write_unapplied(out, &pending, status, &error)?;
        drop(pending);
        if self.ended {
            return Ok(());
        }
        // The rest is written as each read is parsed, so what is held is one
        // read's operations and a partial line: no slice, and no grant.
        drop(self.grant.take());
        let failed = loop {
            let n = match body.read(buffer) {
                Ok(0) => break self.reader.finish().err(),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => break Some(unreadable(&e)),
            };
            if let Err(e) = self.reader.feed(buffer.get(..n).unwrap_or_default()) {
                break Some(e);
            }
            let ops = self.reader.take();
            response::write_unapplied(out, &ops, status, &error)?;
        };
        let ops = self.reader.take();
        response::write_unapplied(out, &ops, status, &error)?;
        if let Some(e) = failed {
            let exception = exception_of(
                &e,
                "parse_exception",
                "the rest of the bulk body could not be read",
            );
            response::write_failed_rest(out, e.status(), &exception)?;
        }
        Ok(())
    }
}

/// `e`'s exception, or one of `kind` with `reason` for an error without one.
fn exception_of(e: &RestError, kind: &'static str, reason: &'static str) -> oss_rest::Exception {
    e.as_exception()
        .cloned()
        .unwrap_or_else(|| oss_rest::Exception::new(kind, reason))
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
