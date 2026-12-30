//! The forward of a request to the serverless cluster that owns its names,
//! and of its answer back.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_rest::{Exception, Request, Response, RestError};

use super::{hop, names, owner, retry, unread};
use crate::plugin_proxy::relay::{self, Failed};
use crate::settings::clusters_live::{LiveClusters, Mapped};

/// How long a forwarded request's body may take to send: the gain pause's
/// floor covers it.
pub(super) const SEND_BY: Duration = Duration::from_secs(300);
/// The longest answer read from another cluster asked a question.
pub(super) const MAX_ASKED: usize = 8 << 20;
/// The bytes of a `409` read to tell a moved slot from any other conflict.
const PEEK: usize = 1 << 10;

/// Sends a request to the cluster that owns its names, and its answer back.
pub(super) struct Forward {
    pub(super) live: Arc<LiveClusters>,
    pub(super) agent: ureq::Agent,
    pub(super) in_flight: AtomicUsize,
    pub(super) max_body: u64,
}

impl Forward {
    /// Sends a request the divert placed to the cluster that owns the
    /// names its path gives.
    pub(super) fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        // The map may have changed since the divert placed the request.
        let mapped = self.mapped()?;
        let names = names::named(req.raw_path()).unwrap_or_default();
        let Some(to) = owner(&mapped, &names)? else {
            return Err(retry(
                "the slot map changed while the request was placed; retry",
            ));
        };
        self.send(&mapped, to, req, resp, None)
    }

    /// Sends a request whose body the handler has read as `body` to the
    /// cluster `to`: a continuation whose id names that cluster.
    pub(super) fn send_read(
        &self,
        to: &str,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        body: Vec<u8>,
    ) -> Result<(), RestError> {
        // A request another cluster sent here is never sent on.
        if req.header(super::HOP_HEADER).is_some() {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "illegal_argument_exception",
                    "a request sent here by another serverless cluster is not sent on",
                ),
            ));
        }
        let mapped = self.mapped()?;
        if to == mapped.this() {
            return Err(retry(
                "the slot map changed while the request was placed; retry",
            ));
        }
        self.send(&mapped, to, req, resp, Some(body))
    }

    /// Asks cluster `to` a question on `req`'s behalf, marked as a hop, and
    /// reads its answer whole, at most [`MAX_ASKED`] bytes reserved first:
    /// the answer's bytes stay reserved on `req`'s body, the rest is given
    /// back.
    pub(super) fn ask(
        &self,
        to: &str,
        req: &mut Request<'_>,
        (method, path, body): (oss_rest::Method, &str, &[u8]),
    ) -> Result<oss_rest::Asked, RestError> {
        if req.header(super::HOP_HEADER).is_some() {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "illegal_argument_exception",
                    "a request sent here by another serverless cluster asks no other",
                ),
            ));
        }
        let mapped = self.mapped()?;
        let Some(origin) = mapped.origin(to) else {
            return Err(retry("the slot map names a cluster with no origin; retry"));
        };
        let _held = self.take()?;
        // The read and, while it grows, its old half beside it.
        let limit = MAX_ASKED.saturating_add(1);
        let limit = limit.saturating_add(limit / 2);
        req.body().reserve(limit)?;
        let marker = hop::marker(&mapped);
        let asked = relay::ask_marked(
            &self.agent,
            origin,
            req,
            (method.as_str(), path, body),
            &marker,
        )
        .map_err(|e| unasked(&format!("{e:?}")))
        .and_then(|answer| {
            let status = answer.status().as_u16();
            let (read, whole) =
                relay::read_capped(answer, MAX_ASKED).map_err(|e| unasked(&format!("{e:?}")))?;
            if whole {
                Ok((status, read))
            } else {
                Err(unasked("its answer was too long to read"))
            }
        });
        // What was not kept is given back; the caller holds the rest while
        // it keeps the answer.
        let kept = asked.as_ref().map_or(0, |(_, read)| read.len());
        req.body().release(limit.saturating_sub(kept));
        let (status, read) = asked?;
        Ok((status, read))
    }

    /// One forward in flight, or `429` past the cap.
    fn take(&self) -> Result<Held<'_>, RestError> {
        let max = self.live.max_forwards();
        if self
            .in_flight
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then(|| n.saturating_add(1))
            })
            .is_err()
        {
            // ALLOC: error path; one message.
            return Err(RestError::exception(
                429,
                Exception::new(
                    "rejected_execution_exception",
                    format!(
                        "more than [{max}] requests are being sent to other serverless clusters"
                    ),
                ),
            ));
        }
        Ok(Held(&self.in_flight))
    }

    fn mapped(&self) -> Result<Arc<Mapped>, RestError> {
        match self.live.routing() {
            Some(Ok(mapped)) => Ok(mapped),
            Some(Err(_)) => Err(unread()),
            None => Err(retry("this node no longer follows a slot map; retry")),
        }
    }

    /// Sends `req` to cluster `to`, its body `read` when the handler read
    /// it, else streamed from the client, and the answer back.
    fn send(
        &self,
        mapped: &Mapped,
        to: &str,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        read: Option<Vec<u8>>,
    ) -> Result<(), RestError> {
        let start = Instant::now();
        let Some(origin) = mapped.origin(to) else {
            return Err(retry("the slot map names a cluster with no origin; retry"));
        };
        let _held = self.take()?;
        let declared = req.body().declared_length();
        if read.is_none() && declared.is_some_and(|n| n > self.max_body) {
            return Err(RestError::too_large());
        }
        // ALLOC: one chunk buffer a forwarded request, and on a 409 a peek
        // of PEEK bytes and one more beside it, reserved first.
        req.body()
            .reserve(relay::CHUNK.saturating_add(PEEK).saturating_add(1))?;
        let marker = hop::marker(mapped);
        let by = start.checked_add(SEND_BY).unwrap_or(start);
        let answer = match read {
            Some(read) => relay::send_read_marked_by(
                &self.agent,
                origin,
                req,
                (read, self.max_body),
                by,
                &marker,
            ),
            None => relay::send_marked_by(
                &self.agent,
                origin,
                req,
                (declared, self.max_body),
                by,
                &marker,
            ),
        }
        .map_err(failed)?;
        // ALLOC: the chunk reserved above.
        let mut chunk = vec![0u8; relay::CHUNK];
        if answer.status().as_u16() != 409 || answer.headers().contains_key("content-encoding") {
            return relay::relay(answer, resp, &mut chunk);
        }
        let peeked = relay::peek(answer, PEEK)?;
        if moved(&peeked.read) {
            return Err(retry(
                "the serverless cluster this request was sent to no longer owns its slot; retry",
            ));
        }
        relay::relay_peeked(peeked, resp, &mut chunk)
    }
}

/// Whether an owner's `409` says the slot moved.
fn moved(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|v| v["error"]["type"] == hop::MOVED)
}

#[cfg(test)]
pub(super) fn moved_for_tests(body: &[u8]) -> bool {
    moved(body)
}

#[cfg(test)]
pub(super) fn failed_for_tests(e: Failed) -> RestError {
    failed(e)
}

/// What a question another cluster could not be asked, or whose answer
/// could not be read, answers: `502`.
fn unasked(why: &str) -> RestError {
    oss_obs::warn!(
        "a question to another serverless cluster failed",
        reason = why
    );
    RestError::exception(
        502,
        Exception::new(
            "serverless_forward_failed_exception",
            "another serverless cluster could not be asked",
        ),
    )
}

/// What a forward that failed answers: `503` only when nothing was sent.
fn failed(e: Failed) -> RestError {
    match e {
        Failed::Connect(_) => {
            retry("the serverless cluster that owns the names took no connection; retry")
        }
        Failed::Target(e) => {
            RestError::exception(400, Exception::new("illegal_argument_exception", e))
        }
        Failed::TooLarge => RestError::too_large(),
        Failed::Timeout => RestError::exception(
            504,
            Exception::new(
                "serverless_forward_timeout_exception",
                "the serverless cluster that owns the names did not answer in time",
            ),
        ),
        // ALLOC: error path; one message.
        Failed::Other(e) => RestError::exception(
            502,
            Exception::new(
                "serverless_forward_failed_exception",
                format!(
                    "sending the request to the serverless cluster that owns its names failed: {e}"
                ),
            ),
        ),
    }
}

/// One forward in flight, given back on drop.
struct Held<'a>(&'a AtomicUsize);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
