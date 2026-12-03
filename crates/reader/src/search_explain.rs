//! The refusal of an `explain` the node cannot answer for a query.

use lucene_search::BooleanQuery;

use crate::failure::Failure;
use crate::fetch::explain;
use crate::search_error::ShardError;

/// Refuses an `explain` of a query whose parts the node does not explain as
/// OpenSearch does, unless the `knn` explanation serves it.
pub(crate) fn refuse(
    source: &crate::dsl::SearchSource,
    knn_explained: bool,
    query: &BooleanQuery,
) -> Result<(), ShardError> {
    if let Some(what) = (source.explain && !knn_explained)
        .then(|| explain::refusal(query))
        .flatten()
    {
        return Err(ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("explain of {what} is not supported by this node yet"),
        )));
    }
    Ok(())
}
