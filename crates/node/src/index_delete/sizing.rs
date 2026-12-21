//! How a delete's register buffers start small and grow, reserving first.

use std::sync::{Mutex, PoisonError};

use oss_meta::{Grow, GrowBuf, MetaError};
use oss_rest::RestError;

use super::refuse;

/// The breaker a refused growth names, as a refused request body does.
pub(super) const BREAKER_LABEL: &str = "<http_request>";

/// The buffer a delete first reads and writes each record through: the
/// common record fits, so a delete reserves six of these, not six of the
/// largest register. A buffer grows, reserving first, only when a record
/// does not fit (oss-meta's `GrowBuf`).
pub(super) const FIRST_BUFFER_BYTES: usize = 64 << 10;

/// The answer to a failed step: a growth the pool refused is its own
/// answer (429), anything else a 500 of `kind`.
pub(super) fn failed(
    kind: &'static str,
    refused: &Mutex<Option<RestError>>,
) -> impl Fn(MetaError) -> RestError + Copy {
    move |e: MetaError| {
        refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| refuse(500, kind, e.to_string()))
    }
}

/// How a delete's buffers grow: from 64 KiB toward the largest register,
/// asking `grow` first. A refusal the grow callback met is kept in
/// `refused`, to answer instead of the step's own failure.
pub(super) struct Sizing<'a> {
    pub(super) max: usize,
    pub(super) grow: Grow<'a>,
    pub(super) refused: &'a Mutex<Option<RestError>>,
}

impl<'a> Sizing<'a> {
    pub(super) fn buffer(&self) -> GrowBuf<'a> {
        GrowBuf::growing(FIRST_BUFFER_BYTES, self.max, self.grow)
    }
}
