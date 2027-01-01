//! Between the follower's rejections and the transport's exceptions: what
//! a stock member answers a Java node with, and what a Java node's failure
//! means to the follower.

use oss_stock_coordination::CallFailure;
use oss_stock_coordination::wire::{Rejection, RejectionKind};
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};

/// `CoordinationStateRejectedException`'s registry id.
const COORDINATION_STATE_ID: i32 = 150;
/// `IncompatibleClusterStateVersionException`'s registry id.
const INCOMPATIBLE_VERSION_ID: i32 = 75;
/// `NodeHealthCheckFailureException`'s registry id.
const UNHEALTHY_ID: i32 = 159;
/// The stream's keys for `IllegalArgumentException` and `IllegalStateException`.
const ILLEGAL_ARGUMENT_KEY: i32 = 6;
pub(crate) const ILLEGAL_STATE_KEY: i32 = 14;

/// The exception a rejection is, as a Java node writes it.
fn exception(rejection: Rejection) -> RemoteException {
    let kind = match rejection.kind {
        RejectionKind::CoordinationState => ExceptionKind::OpenSearch(COORDINATION_STATE_ID),
        RejectionKind::IncompatibleVersion => ExceptionKind::OpenSearch(INCOMPATIBLE_VERSION_ID),
        RejectionKind::IllegalArgument => ExceptionKind::Jdk(ILLEGAL_ARGUMENT_KEY),
        RejectionKind::IllegalState => ExceptionKind::Jdk(ILLEGAL_STATE_KEY),
    };
    RemoteException {
        kind: Some(kind),
        message: Some(rejection.message),
        complete: true,
        ..RemoteException::default()
    }
}

/// A rejection as the exception this node answers with; the transport
/// wraps it in the `RemoteTransportException` naming this node and the
/// action (`OutboundHandler.sendErrorResponse`).
pub(crate) fn answer(rejection: Rejection) -> RemoteException {
    exception(rejection)
}

/// `IllegalArgumentException(message)`: a request this member will not
/// answer, said why.
pub(crate) fn illegal_argument(message: &str) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT_KEY)),
        // ALLOC: one message per refused request.
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

/// What a failed call means to the follower, and whether the connection
/// to the peer is gone (`ConnectTransportException` in the Java, which
/// fails a leader at once; any other failure counts toward the retries).
pub(crate) fn failure(error: CallError) -> (CallFailure, bool) {
    match error {
        CallError::Timeout | CallError::Busy | CallError::TooLarge => {
            (CallFailure::TimedOut, false)
        }
        CallError::Remote(remote) | CallError::Unauthorized(remote) => {
            (remote_failure(remote.root()), false)
        }
        CallError::Refused
        | CallError::Unreached
        | CallError::Io(_)
        | CallError::WrongPeer(_)
        | CallError::OtherVersion(_) => (CallFailure::Disconnected, true),
    }
}

fn remote_failure(root: &RemoteException) -> CallFailure {
    let message = root.message.clone().unwrap_or_default();
    match root.kind {
        Some(ExceptionKind::OpenSearch(UNHEALTHY_ID)) => CallFailure::Unhealthy,
        Some(ExceptionKind::OpenSearch(COORDINATION_STATE_ID)) => {
            CallFailure::Remote(Rejection::coordination(message))
        }
        Some(ExceptionKind::OpenSearch(INCOMPATIBLE_VERSION_ID)) => {
            CallFailure::Remote(Rejection::incompatible(message))
        }
        Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT_KEY)) => CallFailure::Remote(Rejection {
            kind: RejectionKind::IllegalArgument,
            message,
        }),
        _ => CallFailure::Remote(Rejection {
            kind: RejectionKind::IllegalState,
            message,
        }),
    }
}

#[cfg(test)]
#[path = "errors_tests.rs"]
mod tests;
