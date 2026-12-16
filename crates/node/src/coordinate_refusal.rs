//! What a search that failed answers.

use oss_coordinator::reduce::aggs::AggsError;
use oss_coordinator::search::SearchFailure;
use oss_reader::aggs::bucket::BUCKET_LIMIT;
use oss_reader::aggs::bucket::terms_collect::too_many_buckets;
use oss_reader::failure::{Failure, SearchError};

use super::ShardError;

/// What a search that failed answers.
pub(in crate::search) fn refusal(failure: SearchFailure<ShardError>) -> Box<SearchError> {
    let (status, failure) = match failure {
        SearchFailure::AllFailed { error } => return error.into_inner(),
        SearchFailure::Merge(e) => (
            400,
            Failure::plain("illegal_argument_exception", e.to_string()),
        ),
        SearchFailure::Fusion(reason) => {
            // ALLOC: error path; one box.
            return Box::new(SearchError::phase_failed(
                400,
                Failure::plain("illegal_argument_exception", reason),
            ));
        }
        SearchFailure::Aggs(AggsError::TooManyBuckets { made }) => {
            let refused = too_many_buckets(made, BUCKET_LIMIT);
            (refused.status, refused.failure)
        }
        SearchFailure::Aggs(AggsError::Script { name, message }) => (
            400,
            // ALLOC: error path; one message.
            Failure::plain("script_exception", format!("[{name}] {message}")),
        ),
        SearchFailure::Aggs(e) => (
            501,
            // ALLOC: error path; one message.
            Failure::plain(
                "status_exception",
                format!("cannot reduce aggregations: {e:?}"),
            ),
        ),
        SearchFailure::Suggest(reason) => {
            // ALLOC: error path; one box.
            return Box::new(SearchError::phase_failed(
                500,
                Failure::plain("illegal_state_exception", reason),
            ));
        }
        SearchFailure::Fetch { shard, reason } => (
            500,
            // ALLOC: error path; one message.
            Failure::plain(
                "exception",
                format!("shard [{shard}] could not fetch its hits: {reason}"),
            ),
        ),
    };
    // ALLOC: error path; one box.
    Box::new(SearchError::request(status, failure))
}
