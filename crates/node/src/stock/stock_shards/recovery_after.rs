//! How a failed recovery attempt ends, as
//! `RecoveryResponseHandler.onException` reads the start request's failure:
//! asked again, let go, or failed.

use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::exception_fields::{CONNECT_TRANSPORT, SHARD_STATE};
use std::time::Duration;

use super::recovery::{RETRY_NETWORK, RETRY_STATE};

/// `CancellableThreads.ExecutionCancelledException`'s registry id.
const CANCELLED: i32 = 2;
/// `IndexNotFoundException`'s.
const INDEX_NOT_FOUND: i32 = 16;
/// `ShardNotFoundException`'s.
const SHARD_NOT_FOUND: i32 = 11;
/// `RecoveryEngineException`'s, which wraps a recovery step's failure.
const RECOVERY_ENGINE: i32 = 76;
/// `DelayRecoveryException`'s.
const DELAY_RECOVERY: i32 = 92;

/// What to do after a failed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum After {
    /// Ask again after the wait.
    Retry(Duration),
    /// Let the copy go with no failure report.
    Drop(String),
    /// Fail the copy for the reason named.
    Fail(String),
}

/// `RecoveryResponseHandler.onException`: whether a failed start request
/// is asked again, and after how long.
pub(crate) fn after(error: &CallError) -> After {
    match error {
        // A lost or refused connection; this client's own sockets busy.
        CallError::Refused | CallError::Unreached | CallError::Io(_) | CallError::Busy => {
            After::Retry(RETRY_NETWORK)
        }
        CallError::Remote(e) | CallError::Unauthorized(e) => remote(e),
        // ALLOC: one reason a failed recovery.
        other => After::Fail(format!("the recovery's start request failed: {other:?}")),
    }
}

fn remote(e: &RemoteException) -> After {
    let mut cause = e.root();
    // A failed recovery step wraps its cause, sometimes twice.
    for _ in 0..2 {
        if cause.kind == Some(ExceptionKind::OpenSearch(RECOVERY_ENGINE))
            && let Some(inner) = cause.cause.as_deref()
        {
            cause = inner.root();
        }
    }
    let message = cause.message.as_deref().unwrap_or("");
    match cause.kind {
        Some(ExceptionKind::OpenSearch(CANCELLED)) => {
            // ALLOC: one reason a dropped recovery.
            After::Drop(format!("source has canceled the recovery: {message}"))
        }
        Some(ExceptionKind::OpenSearch(id))
            if SHARD_STATE.contains(&id)
                || id == INDEX_NOT_FOUND
                || id == SHARD_NOT_FOUND
                || id == DELAY_RECOVERY =>
        {
            After::Retry(RETRY_STATE)
        }
        Some(ExceptionKind::OpenSearch(id)) if CONNECT_TRANSPORT.contains(&id) => {
            After::Retry(RETRY_NETWORK)
        }
        // ALLOC: one reason a failed recovery.
        _ => After::Fail(format!("the primary failed the recovery: {message}")),
    }
}
