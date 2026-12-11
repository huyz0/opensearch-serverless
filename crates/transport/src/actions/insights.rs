//! A node's own top queries, asked for by the node that answers the
//! cluster-wide `GET /_insights/top_queries`.
//!
//! The call is this project's own: no Java node sends or answers it. It
//! names the metric, how many records and the two filters; the node answers
//! the records of its own windows that match, as the REST body its own
//! `local=true` route writes.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/insights/call`.
pub const INSIGHTS_ACTION: &str = "internal:serverless/insights/call";

/// The most bytes of an answer's body.
const MAX_BODY: usize = 4 << 20;

/// The most records a request may ask for.
pub const MAX_SIZE: u32 = 1_000;

/// What a node is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsightsRequest {
    /// `latency`, `io` or `bytes`.
    pub metric: String,
    /// How many records at most, 1 to [`MAX_SIZE`].
    pub size: u32,
    /// Only this tenant's; empty for any.
    pub tenant: String,
    /// Only records sent with this `X-Opaque-Id`; empty for any.
    pub opaque_id: String,
    /// Only records of this trace; empty for any. Written last, and read
    /// only when the request has more bytes, so a node of an earlier build
    /// that sends none is understood.
    pub trace_id: String,
}

impl InsightsRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.metric)?;
        out.vint(i32::try_from(self.size).unwrap_or(i32::MAX))?;
        out.string(&self.tenant)?;
        out.string(&self.opaque_id)?;
        out.string(&self.trace_id)
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// As the reads it makes; a size outside 1 to [`MAX_SIZE`] is malformed.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "an insights request";
        let metric = input.string(WHAT)?;
        let size = u32::try_from(input.vint(WHAT)?)
            .ok()
            .filter(|n| (1..=MAX_SIZE).contains(n))
            .ok_or_else(|| WireError::malformed(WHAT, "a size outside 1 to 1000"))?;
        let tenant = input.string(WHAT)?;
        let opaque_id = input.string(WHAT)?;
        let trace_id = if input.remaining() > 0 {
            input.string(WHAT)?
        } else {
            String::new() // ALLOC: empty, no heap.
        };
        Ok(Self {
            metric,
            size,
            tenant,
            opaque_id,
            trace_id,
        })
    }
}

/// The REST answer of the node asked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InsightsResponse {
    /// The HTTP status.
    pub status: u16,
    /// The JSON body.
    pub body: String,
}

impl InsightsResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit or the body cap.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.body.len() > MAX_BODY {
            return Err(WireError::too_large(
                "an insights answer",
                MAX_BODY,
                self.body.len(),
            ));
        }
        out.vint(i32::from(self.status))?;
        out.string(&self.body)
    }

    /// Reads an answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes; a status outside HTTP's is malformed.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "an insights answer";
        let status = u16::try_from(input.vint(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a status past HTTP's"))?;
        if !(100..600).contains(&status) {
            return Err(WireError::malformed(WHAT, "a status past HTTP's"));
        }
        let body = input.string(WHAT)?;
        if body.len() > MAX_BODY {
            return Err(WireError::malformed(WHAT, "a body past the cap"));
        }
        Ok(Self { status, body })
    }
}
