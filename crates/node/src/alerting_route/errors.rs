//! The errors the alerting routes answer: the plugin's `alerting_exception`
//! with the Java exception it wraps, a bad request, a missing monitor, a
//! refused body, and what a failed store call answers.

use oss_blob::BlobError;
use oss_format::FormatError;
use oss_meta::MetaError;
use oss_rest::{Exception, RestError};

use super::Refused;
use crate::route_util::refuse;

pub(super) fn bad(reason: impl Into<String>) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

/// The plugin's `alerting_exception`, with the Java exception it wraps as
/// the cause.
pub(super) fn alerting(status: u16, reason: impl Into<String>, cause: Option<String>) -> RestError {
    let mut exception = Exception::new("alerting_exception", reason).with_own_root();
    if let Some(cause) = cause {
        exception = exception.caused_by(Exception::new("exception", cause));
    }
    RestError::exception(status, exception)
}

/// A status exception of an OpenSearch action, as the plugin wraps it.
pub(super) fn status_cause(reason: &str) -> Option<String> {
    // ALLOC: error path; one message.
    Some(format!(
        "org.opensearch.OpenSearchStatusException: {reason}"
    ))
}

pub(super) fn not_found() -> RestError {
    alerting(
        404,
        "Monitor not found.",
        status_cause("Monitor not found."),
    )
}

pub(super) fn refused(r: Refused) -> RestError {
    alerting(r.status, r.reason, r.cause)
}

/// What a failed store call answers.
pub(super) fn failed(e: &MetaError) -> RestError {
    match e {
        MetaError::Contended => refuse(503, "alerting_exception", e.to_string()),
        // A full index or registry shard.
        MetaError::Format(FormatError::TooLarge { .. }) => {
            refuse(429, "too_many_requests_exception", e.to_string())
        }
        MetaError::Format(_) | MetaError::InvalidArgument(_) => bad(e.to_string()),
        // A store that is full, shedding load or out of buffers: retry later.
        MetaError::Blob(BlobError::CapacityExceeded | BlobError::Throttled | BlobError::Busy) => {
            // ALLOC: error path; one message.
            refuse(429, "too_many_requests_exception", e.to_string())
        }
        // Unavailable, or another conditional write in flight: retrying may succeed.
        MetaError::Blob(BlobError::Unavailable | BlobError::Conflict) => {
            // ALLOC: error path; one message.
            refuse(503, "alerting_exception", e.to_string())
        }
        // ALLOC: error path; one message.
        other => refuse(500, "alerting_exception", other.to_string()),
    }
}
