//! Admission and execution for the public search route.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::response::write_response;
use oss_reader::search::{hits_bytes_at_effort, search_at_effort};
use oss_rest::{JSON, Length, Request, Response, RestError};

use super::{Answer, SearchService, multi, scope, send, uri_query};
#[cfg(feature = "coordinator")]
use super::{cold_cap, plan};

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_search`.
    pub fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let Some(pressure) = self.pressure.get() else {
            return self.handle_gated(req, resp);
        };
        let started = Instant::now();
        let result = self.handle_gated(req, resp);
        pressure.record(Instant::now(), started.elapsed());
        result
    }

    fn handle_gated(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let scroll = req.param("scroll");
        let targets = match scroll {
            Some(_) => multi::Targets::One,
            None => self.resolve_targets(req)?,
        };
        // Held to the end of the search, then the permit, if any, goes back.
        let _admitted = self.slots.get().and_then(|slots| {
            let index = req.path_param("index")?;
            slots.admit(&index)
        });
        if let Some(keep) = scroll {
            return self.scroll_start(req, resp, &keep);
        }
        if !matches!(targets, multi::Targets::One) {
            return self.handle_resolved(req, resp, targets);
        }
        self.handle_admitted(req, resp)
    }

    fn handle_admitted(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let started = Instant::now();
        let view = match self.security_view(req) {
            Ok(view) => view,
            Err(Answer::Rest(e)) => return Err(e),
            Err(Answer::Search(e)) => return send(resp, &e),
        };
        let mut source = match uri_query::read_search_source(req, view.as_ref(), self.lookup_docs())
        {
            Ok(source) => source,
            Err(Answer::Rest(e)) => return Err(e),
            Err(Answer::Search(e)) => return send(resp, &e),
        };
        let named = req.path_param("index");
        #[cfg(feature = "coordinator")]
        let mut reads = plan::PlanReads::default();
        #[cfg(feature = "coordinator")]
        let planned = match self.plan_first(req, &mut source, named.as_deref(), &mut reads) {
            Ok(planned) => planned,
            Err(answer) => return self.answer_failed(resp, answer),
        };
        if let Err(answer) = self.run_pipeline(req, &mut source, named.as_deref()) {
            return self.answer_failed(resp, answer);
        }
        match scope::narrow(&mut source, view.as_ref()) {
            Ok(()) => {}
            Err(Answer::Rest(e)) => return Err(e),
            Err(Answer::Search(e)) => return send(resp, &e),
        }
        let Some(index) = req.path_param("index") else {
            return match self.handle_pit(req, resp, &source, started) {
                Ok(()) => Ok(()),
                Err(Answer::Rest(e)) => Err(e),
                Err(Answer::Search(e)) => send(resp, &e),
            };
        };
        if source.pit.is_some() {
            return Err(RestError::illegal_argument(
                "a search of a point in time names no index: the view holds it",
            ));
        }
        #[cfg(feature = "coordinator")]
        match planned.map_or_else(|| self.asked_plan(&index, req, &mut reads), Ok) {
            Ok(plan) if plan.0 > 1 || plan.1.is_some() => {
                let partial = cold_cap::allow_partial(req)?;
                return self
                    .handle_planned(resp, &index, &plan, &mut reads, &source, partial, started);
            }
            Ok(_) => {}
            Err(answer) => return self.answer_failed(resp, answer),
        }
        if let Some(done) = self.hybrid_route(
            resp,
            &index,
            &source,
            started,
            #[cfg(feature = "coordinator")]
            &reads,
        ) {
            return done;
        }
        #[cfg(feature = "coordinator")]
        let ahead = reads.ahead(&index, 0);
        #[cfg(not(feature = "coordinator"))]
        let ahead = oss_reader::ReadAhead::default();
        let mut open = match self.open_shard_ahead(&index, 0, true, ahead) {
            Ok(held) => held,
            Err(Answer::Rest(e)) => return Err(e),
            Err(Answer::Search(e)) => return send(resp, &e),
        };
        let analyzer = Analyzer::standard(None);
        // A search of a shard on node disks that no holder answered, open
        // on an older commit, is asked once more on the newest.
        let mut retried = false;
        let (held, view, mut hits) = loop {
            let (held, view) = match self.fresh_held(Arc::clone(&open), true) {
                Ok(opened) => opened,
                Err(Answer::Rest(e)) => return Err(e),
                Err(Answer::Search(e)) => return send(resp, &e),
            };
            let shard = view.as_deref().unwrap_or(&held.shard);
            #[cfg(feature = "coordinator")]
            let meta = reads.meta(&index).map(AsRef::as_ref);
            #[cfg(not(feature = "coordinator"))]
            let meta = None;
            let effort = self
                .index_effort(&index, shard, &source, meta, true)
                .map_err(|e| RestError::breaker(&e, "request_bodies", "<knn_settings>", false))?;
            req.body()
                .reserve(hits_bytes_at_effort(&source, shard, effort))?;
            match search_at_effort(
                shard,
                &index,
                &source,
                &analyzer,
                held.pinned.as_deref(),
                effort,
            ) {
                Ok(hits) => {
                    if retried {
                        self.older_answered();
                    }
                    break (held, view, hits);
                }
                Err(e) => {
                    let shard_failure = ShardFailure {
                        // ALLOC: error path; the index name.
                        index: index.clone().into_owned(),
                        shard: 0,
                        // ALLOC: error path; the node id.
                        node: self.node_id.clone(),
                    };
                    let failure = SearchError::on_shard(e.status, e.failure, shard_failure);
                    if !retried && let Some(newest) = self.newer_after(&open, (&index, 0), &failure)
                    {
                        retried = true;
                        open = newest;
                        continue;
                    }
                    return send(resp, &failure);
                }
            }
        };
        let shard = view.as_deref().unwrap_or(&held.shard);
        if let Err(e) = hits.finish(source.response_size_cap) {
            return send(resp, &e);
        }
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut body = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        let pool = req.body();
        let mut reserve = |n| {
            pool.reserve(n)
                // ALLOC: error path; one box.
                .map_err(|_| std::io::Error::other("the request-body pool is full"))
        };
        write_response(
            &mut body,
            shard,
            &index,
            &self.node_id,
            &hits,
            took,
            &mut reserve,
        )?;
        body.flush()?;
        body.finish()
    }
}
