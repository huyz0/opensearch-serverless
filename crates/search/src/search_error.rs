//! The failure a search of one shard ends in.

use crate::failure::Failure;

/// How `ScriptScoreQuery`'s refusal of a script score begins.
const INVALID_SCRIPT_SCORE: &str = "script_score script returned an invalid score [";

/// A failure on the shard, with the HTTP status it answers with.
#[derive(Clone, Debug, PartialEq)]
pub struct ShardError {
    /// The status.
    pub status: u16,
    /// The exception.
    pub failure: Failure,
}

impl ShardError {
    pub(crate) fn bad_request(failure: Failure) -> Self {
        Self {
            status: 400,
            failure,
        }
    }

    /// Failure during vector or percolate preparation. A refused residency
    /// reservation is retryable; existing validation failures stay HTTP 400.
    pub(crate) fn of_prepared_query(failure: Failure, index: &str, uuid: &str) -> Self {
        let status = if failure.kind == "circuit_breaking_exception" {
            429
        } else {
            400
        };
        Self {
            status,
            failure: crate::lucene_query::shard_failure(failure, index, uuid),
        }
    }

    /// A filter or an aggregation's queries that did not plan: the client's
    /// fault, except an `AggregationExecutionException`, which stock answers
    /// as a server error.
    pub(crate) fn of_plan(failure: Failure) -> Self {
        let status = if failure.kind == "aggregation_execution_exception" {
            500
        } else {
            400
        };
        Self { status, failure }
    }

    /// A query that did not build: the client's fault, except a pinned
    /// analyzer that could not run, which is the node's and is retried.
    pub(crate) fn of_query(failure: Failure) -> Self {
        let busy = failure.kind == "extension_busy"
            || failure
                .cause
                .as_ref()
                .is_some_and(|c| c.kind == "extension_busy");
        let status = if busy {
            429
        } else if failure.kind == "extension_unavailable" {
            503
        } else {
            match failure.kind {
                "resource_not_found_exception" => 404,
                "circuit_breaking_exception" => 429,
                "ltr_store_failure" => 500,
                _ => 400,
            }
        };
        Self { status, failure }
    }

    pub(crate) fn lucene(error: lucene_search::Error) -> Self {
        if let lucene_search::Error::Store(source) = &error
            && source.is_local_input_capacity()
        {
            return Self {
                status: 429,
                // ALLOC: error path; one circuit-breaker message.
                failure: Failure::plain("circuit_breaking_exception", source.to_string()),
            };
        }
        Self::engine(error)
    }

    pub(crate) fn engine(e: impl std::fmt::Display) -> Self {
        // ALLOC: error path; one message.
        let message = e.to_string();
        if let Some(failure) = crate::script_failure::of_message(&message) {
            return Self::bad_request(failure);
        }
        // `ScriptScoreQuery`'s refusal of a NaN or negative script score,
        // an `IllegalArgumentException` in Java.
        if let Some(at) = message.find(INVALID_SCRIPT_SCORE) {
            // ALLOC: error path; one message.
            return Self::bad_request(Failure::plain(
                "illegal_argument_exception",
                message[at..].to_owned(),
            ));
        }
        // No holder of a shard on node disks answered: retryable.
        if message.contains(oss_blob::NO_HOLDER) {
            return Self {
                status: 503,
                failure: Failure::opensearch(crate::failure::NO_SHARD_AVAILABLE, message),
            };
        }
        Self {
            status: 500,
            // ALLOC: error path; one message.
            failure: Failure::opensearch("exception", message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(cause: &'static str) -> Failure {
        Failure::opensearch("query_shard_exception", "failed to create query")
            .caused_by(Failure::plain(cause, "why"))
    }

    #[test]
    fn local_input_capacity_is_retryable_but_unrelated_io_stays_an_engine_error() {
        let capacity = lucene_store::Error::local_input_capacity("need 4096 B".into()).into();
        let error = ShardError::lucene(capacity);
        assert_eq!(error.status, 429);
        assert_eq!(error.failure.kind, "circuit_breaking_exception");
        let other = lucene_store::Error::Io(std::io::Error::other("download failed")).into();
        assert_eq!(ShardError::lucene(other).status, 500);
    }

    // docs/specs/ebs-accept AC-7
    #[test]
    fn a_read_no_holder_answered_is_a_retryable_503_through_the_engines_wrapping() {
        // As the engine store wraps a store failure.
        let io = std::io::Error::other(oss_blob::BlobError::NoHolder);
        let error = ShardError::lucene(lucene_store::Error::Io(io).into());
        assert_eq!(error.status, 503);
        assert_eq!(error.failure.kind, crate::failure::NO_SHARD_AVAILABLE);
        let other = std::io::Error::other(oss_blob::BlobError::Unavailable);
        assert_eq!(
            ShardError::lucene(lucene_store::Error::Io(other).into()).status,
            500
        );
    }

    #[test]
    fn a_query_that_found_no_capacity_for_a_module_call_is_retryable() {
        assert_eq!(ShardError::of_query(wrapped("extension_busy")).status, 429);
        assert_eq!(
            ShardError::of_query(Failure::plain("extension_busy", "why")).status,
            429
        );
        assert_eq!(
            ShardError::of_query(Failure::plain("extension_unavailable", "why")).status,
            503
        );
        assert_eq!(
            ShardError::of_query(wrapped("extension_unavailable")).status,
            400,
            "an unavailable module under a wrapped failure answers as before"
        );
        assert_eq!(ShardError::of_query(wrapped("other")).status, 400);
    }
}
