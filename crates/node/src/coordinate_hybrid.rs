//! What a hybrid search needs before any shard runs.

use std::time::Instant;

use oss_blob::BlobStore;
use oss_coordinator::search::SearchFailure;
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{Failure, SearchError};
use oss_rest::{Response, RestError};

use super::{SearchService, ShardError, Visit};

impl<S: BlobStore + 'static> SearchService<S> {
    /// Answers a hybrid search through the merge, even over one shard; `None`
    /// for any other search.
    pub(in crate::search) fn hybrid_route(
        &self,
        resp: &mut Response<'_>,
        index: &str,
        source: &SearchSource,
        started: Instant,
        reads: &crate::search::plan::PlanReads,
    ) -> Option<Result<(), RestError>> {
        oss_reader::hybrid::of(source)?;
        Some(self.handle_sharded(resp, index, Visit::one(reads), source, started))
    }
}

impl<'a> Visit<'a> {
    /// One shard, through the merge: a hybrid search fuses its sub-queries
    /// where the shards' answers meet.
    pub(in crate::search) const fn one(reads: &'a crate::search::plan::PlanReads) -> Self {
        Self {
            shards: 1,
            only: None,
            members: None,
            stop: None,
            reads: Some(reads),
            skipped: 0,
        }
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// What a `hybrid` search needs before any shard runs: the fusion its
    /// pipeline set, a pagination depth for a page past the first, and
    /// weights that fit its sub-queries. `None` for any other search.
    pub(super) fn hybrid_gate(
        &self,
        index: &str,
        source: &SearchSource,
    ) -> Result<Option<oss_reader::fusion::Fusion>, SearchFailure<ShardError>> {
        let Some(h) = oss_reader::hybrid::of(source) else {
            return Ok(None);
        };
        let refused = |error: Box<SearchError>| SearchFailure::AllFailed {
            error: ShardError(error),
        };
        if let Err(e) = oss_reader::hybrid::refusal(source) {
            return Err(refused(Box::new(SearchError::request(e.status, e.failure))));
        }
        let Some(mut fusion) = source.fusion.clone() else {
            return Err(refused(Box::new(SearchError::request(
                400,
                Failure::plain(
                    "illegal_argument_exception",
                    "a [hybrid] query needs a search pipeline with a normalization-processor",
                ),
            ))));
        };
        if h.pagination_depth.is_none() && source.from > 0 {
            return Err(refused(Box::new(SearchError::on_shard(
                400,
                Failure::plain(
                    "illegal_argument_exception",
                    "pagination_depth param is missing in the search request",
                ),
                oss_reader::failure::ShardFailure {
                    // ALLOC: error path; the index name.
                    index: index.to_owned(),
                    shard: 0,
                    // ALLOC: error path; the node id.
                    node: self.node_id.clone(),
                },
            ))));
        }
        fusion
            .check(h.queries.len())
            .map_err(SearchFailure::Fusion)?;
        fusion.min_score = source.min_score;
        fusion.sorted = oss_reader::hybrid::field_sorted(source);
        Ok(Some(fusion))
    }
}
