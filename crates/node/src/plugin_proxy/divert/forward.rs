//! The forward of a diverted request to the stock cluster and of its
//! answer back; a bulk on a path index goes through [`BulkScan`].

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use oss_rest::{Exception, Request, Response, RestError};

use super::bulk_scan::{BulkScan, MAX_LINE};
use super::{Upstream, names, unavailable};
use crate::plugin_proxy::relay::{self, Failed};

/// Sends a diverted request to the stock cluster and its answer back.
pub(super) struct Forward {
    pub(super) upstream: Arc<Upstream>,
    pub(super) agent: ureq::Agent,
    pub(super) in_flight: AtomicUsize,
    pub(super) max_body: u64,
}

impl Forward {
    pub(super) fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let start = Instant::now();
        let origin = self
            .upstream
            .origin()
            .ok_or_else(|| unavailable("serverless.stock.upstream was cleared; retry"))?;
        let max = self.upstream.max_forwards.load(Ordering::Relaxed).max(1);
        let held = self
            .in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then(|| n.saturating_add(1))
            });
        if held.is_err() {
            // ALLOC: error path; one message.
            return Err(RestError::exception(
                429,
                Exception::new(
                    "rejected_execution_exception",
                    format!("more than [{max}] requests are being sent to the stock cluster"),
                ),
            ));
        }
        let held = Held(&self.in_flight);
        let declared = req.body().declared_length();
        if declared.is_some_and(|n| n > self.max_body) {
            return Err(RestError::too_large());
        }
        let written = names::written(req.method(), req.raw_path()).is_some();
        if written {
            refuse_pipeline(req)?;
        }
        // A write's body is sent until this, never after.
        let by = start
            .checked_add(self.upstream.forward_write())
            .unwrap_or(start);
        let answer = if written && is_bulk(req.raw_path()) {
            match self.send_bulk(&origin, req, declared, (start, by))? {
                Ok(answer) => answer,
                Err(why) => {
                    // The slot is given back before the client's body is
                    // read to its end: a slow client holds none.
                    drop(held);
                    drain(req, self.max_body)?;
                    return Err(RestError::exception(
                        400,
                        Exception::new("illegal_argument_exception", why),
                    ));
                }
            }
        } else {
            // ALLOC: one chunk buffer a forwarded read, CHUNK bytes, reserved first.
            req.body().reserve(relay::CHUNK)?;
            if written {
                relay::send_by(&self.agent, &origin, req, declared, self.max_body, by)
            } else {
                relay::send(&self.agent, &origin, req, declared, self.max_body)
            }
            .map_err(|e| late(e, written.then_some((start, by))))?
        };
        // ALLOC: the chunk reserved above.
        let mut chunk = vec![0u8; relay::CHUNK];
        relay::relay(answer, resp, &mut chunk)
    }
}

impl Forward {
    /// Sends a bulk on its path index, its action lines checked as they
    /// stream ([`BulkScan`]): the upstream's answer, or why the bulk was
    /// refused, in which case Java got it cut short on a dropped
    /// connection and the client's body is not read to its end.
    fn send_bulk(
        &self,
        origin: &str,
        req: &mut Request<'_>,
        declared: Option<u64>,
        (start, by): (Instant, Instant),
    ) -> Result<Result<relay::Answer, String>, RestError> {
        refuse_media(req)?;
        // ALLOC: one name, the request line's.
        let index = names::written(req.method(), req.raw_path())
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default();
        // ALLOC: the relay's chunk, the scan's held line, and the reader's
        // carry (a body chunk and a released line), reserved first.
        req.body()
            .reserve(relay::CHUNK.saturating_add(MAX_LINE.saturating_mul(2)))?;
        let mut scan = BulkScan::new(&index);
        let sent = relay::send_gated(
            &self.agent,
            origin,
            req,
            declared,
            self.max_body,
            &mut scan,
            by,
        );
        match (sent, scan.refused()) {
            // ALLOC: error path; one message.
            (_, Some(why)) => Ok(Err(why.to_owned())),
            (sent, None) => sent.map(Ok).map_err(|e| late(e, Some((start, by)))),
        }
    }
}

/// Whether `path` is a bulk on a path index.
fn is_bulk(path: &str) -> bool {
    path.trim_end_matches('/').ends_with("/_bulk")
}

/// Refuses, before any of its body is read, a write naming an ingest
/// pipeline: a processor may set `_index`, and Java would auto-create
/// that index.
fn refuse_pipeline(req: &Request<'_>) -> Result<(), RestError> {
    if req.param("pipeline").is_none() {
        return Ok(());
    }
    Err(RestError::exception(
        400,
        Exception::new(
            "illegal_argument_exception",
            "a write sent to the stock cluster names no ingest pipeline, which could send it to another index",
        ),
    ))
}

/// Refuses, before any of its body is read, a bulk the scan cannot read:
/// one not sent as JSON lines. Java takes some of these (SMILE, CBOR,
/// vendor JSON types); a route node does not.
fn refuse_media(req: &Request<'_>) -> Result<(), RestError> {
    let sent = req.header("content-type").unwrap_or("");
    let media = sent
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(media.as_str(), "application/json" | "application/x-ndjson") {
        return Ok(());
    }
    // ALLOC: error path; one message.
    Err(RestError::exception(
        406,
        Exception::new(
            "illegal_argument_exception",
            format!(
                "Content-Type header [{sent}] is not supported for a bulk sent to the stock cluster: send application/json or application/x-ndjson"
            ),
        ),
    ))
}

/// Reads what is left of a refused request's body, the whole body at most
/// `most` bytes, so the client is answered on a connection that stays
/// usable.
fn drain(req: &mut Request<'_>, most: u64) -> Result<(), RestError> {
    while req.body().next_chunk()?.is_some() {
        if req.body().bytes_read() > most {
            return Err(RestError::too_large());
        }
    }
    Ok(())
}

/// One read in flight, given back on drop.
struct Held<'a>(&'a AtomicUsize);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a relay failure of a write sent until `by` answers: a timeout
/// past `by` is the body's deadline, logged, not the stock cluster's.
fn late(e: Failed, by: Option<(Instant, Instant)>) -> RestError {
    match (e, by) {
        (Failed::Timeout, Some((start, by))) if Instant::now() >= by => {
            oss_obs::info!(
                "a forwarded write's body was cut short at its deadline",
                elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
            );
            RestError::exception(
                504,
                Exception::new(
                    "stock_forward_timeout_exception",
                    "the request body was not sent to the stock cluster within serverless.stock.forward_write_seconds",
                ),
            )
        }
        (e, _) => failed(e),
    }
}

/// What a relay failure answers.
fn failed(e: Failed) -> RestError {
    match e {
        Failed::Connect(e) => unavailable(&format!("the stock cluster took no connection: {e}")),
        Failed::Target(e) => {
            RestError::exception(400, Exception::new("illegal_argument_exception", e))
        }
        Failed::TooLarge => RestError::too_large(),
        Failed::Timeout => RestError::exception(
            504,
            Exception::new(
                "stock_forward_timeout_exception",
                "the stock cluster did not answer in time",
            ),
        ),
        // ALLOC: error path; one message.
        Failed::Other(e) => RestError::exception(
            502,
            Exception::new(
                "stock_forward_failed_exception",
                format!("sending the request to the stock cluster failed: {e}"),
            ),
        ),
    }
}

#[cfg(test)]
#[path = "forward_tests.rs"]
mod tests;
