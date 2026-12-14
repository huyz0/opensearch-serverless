//! Search execution and rendering for callers that collect response bytes.

use std::time::Instant;

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
use oss_mem::{Pool, Reservation};
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::response::write_response;
use oss_reader::search::{hits_bytes_at_effort, search_at_effort};
use oss_rest::RestError;

use super::uri_query::route::Route;
use super::{Answer, SearchService};

impl<S: BlobStore + 'static> SearchService<S> {
    /// The response bytes of searching `index` for `source`.
    pub(super) fn search_bytes(
        &self,
        index: &str,
        source: &SearchSource,
    ) -> Result<Vec<u8>, Answer> {
        self.search_bytes_routed(index, source, Route::default(), None)
    }

    /// As [`Self::search_bytes`], over the shards `route` names.
    pub(super) fn search_bytes_routed(
        &self,
        index: &str,
        source: &SearchSource,
        route: Route<'_>,
        stop: Option<super::Stop<'_>>,
    ) -> Result<Vec<u8>, Answer> {
        let started = Instant::now();
        #[cfg(feature = "coordinator")]
        let mut reads = super::plan::PlanReads::default();
        #[cfg(feature = "coordinator")]
        {
            let (shards, only) = self.shard_plan(index, route, &mut reads)?;
            let hybrid = oss_reader::hybrid::of(source).is_some(); // fused by the merge, even on one shard
            if shards > 1 || only.is_some() || hybrid {
                let visit = super::coordinate::Visit {
                    shards,
                    only: only.as_deref(),
                    members: None,
                    stop,
                    reads: Some(&reads),
                    skipped: 0,
                };
                return self.coordinate_bytes(index, visit, source, started);
            }
        }
        #[cfg(not(feature = "coordinator"))]
        {
            let _ = route;
            super::search_pipeline_run::refuse_hybrid(source)?;
        }
        if stop.is_some_and(|stop| stop())
            || super::stop::current().is_some_and(|c| c.is_cancelled())
        {
            return Err(Answer::Search(super::cancelled()));
        }
        #[cfg(feature = "coordinator")]
        let ahead = reads.ahead(index, 0);
        #[cfg(not(feature = "coordinator"))]
        let ahead = oss_reader::ReadAhead::default();
        let held = self.open_shard_ahead(index, 0, true, ahead)?;
        let (held, view) = self.fresh_held(held, true)?;
        let shard = view.as_deref().unwrap_or(&held.shard);
        #[cfg(feature = "coordinator")]
        let meta = reads.meta(index).map(AsRef::as_ref);
        #[cfg(not(feature = "coordinator"))]
        let meta = None;
        let effort = self
            .index_effort(index, shard, source, meta, true)
            .map_err(|e| {
                Answer::Rest(RestError::breaker(
                    &e,
                    "request_bodies",
                    "<knn_settings>",
                    false,
                ))
            })?;
        let mut grants: Vec<Reservation> = Vec::new();
        let mut reserve = |n: usize| {
            self.budget
                .try_reserve(Pool::RequestBodies, n)
                // ALLOC: error path; one box.
                .map_err(|_| std::io::Error::other("the request-body pool is full"))
                // ALLOC: one entry a render.
                .map(|g| grants.push(g))
        };
        reserve(hits_bytes_at_effort(source, shard, effort))
            .map_err(|e| Answer::Rest(RestError::from(e)))?;
        let analyzer = Analyzer::standard(None);
        let mut hits = search_at_effort(
            shard,
            index,
            source,
            &analyzer,
            held.pinned.as_deref(),
            effort,
        )
        .map_err(|e| {
            let shard_failure = ShardFailure {
                // ALLOC: error path; the index name.
                index: index.to_owned(),
                shard: 0,
                // ALLOC: error path; the node id.
                node: self.node_id.clone(),
            };
            Answer::Search(Box::new(SearchError::on_shard(
                e.status,
                e.failure,
                shard_failure,
            )))
        })?;
        hits.finish(source.response_size_cap)
            .map_err(Answer::Search)?;
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        // ALLOC: one response, bounded by the reservations above.
        let mut out = Vec::new();
        write_response(
            &mut out,
            shard,
            index,
            &self.node_id,
            &hits,
            took,
            &mut reserve,
        )
        .map_err(|e| Answer::Rest(RestError::from(e)))?;
        Ok(out)
    }
}
