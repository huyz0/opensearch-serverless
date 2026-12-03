//! What a node without the coordinator role does with a hybrid search.

use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_rest::RestError;

use super::SearchService;

impl<S: BlobStore + 'static> SearchService<S> {
    /// A hybrid search is fused by the coordinator role; without it the search is refused.
    pub(super) fn hybrid_route(
        &self,
        resp: &mut oss_rest::Response<'_>,
        _index: &str,
        source: &SearchSource,
        _started: Instant,
    ) -> Option<Result<(), RestError>> {
        oss_reader::hybrid::of(source)?;
        let failure = oss_reader::failure::Failure::plain(
            "not_implemented",
            "a [hybrid] query needs the coordinator role on this node",
        );
        Some(super::send(
            resp,
            &oss_reader::failure::SearchError::request(501, failure),
        ))
    }
}

/// Refuses a hybrid `source` on a node without the coordinator role.
pub(super) fn refuse(source: &SearchSource) -> Result<(), super::Answer> {
    if oss_reader::hybrid::of(source).is_none() {
        return Ok(());
    }
    let failure = oss_reader::failure::Failure::plain(
        "not_implemented",
        "a [hybrid] query needs the coordinator role on this node",
    );
    Err(super::Answer::Search(Box::new(
        oss_reader::failure::SearchError::request(501, failure),
    )))
}
