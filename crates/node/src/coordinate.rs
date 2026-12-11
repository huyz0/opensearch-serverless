//! A search over all of an index's shards, run by this node's own readers.
//!
//! The coordinator's merge needs each shard's hits and then the page's hits
//! written from the shards that ranked them. Here every shard is a shard of
//! this node's [`SearchService`]; a node that forwards to another is a
//! different [`Shards`].

use std::fmt;
use std::io::{self, Write};
use std::sync::Mutex;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_coordinator::reduce::aggs::AggsError;
use oss_coordinator::search::{Params, SearchFailure, Shards, TopHitsWindow, search};
use oss_format::PointInTime;
use oss_mem::{Pool, Reservation};
use oss_reader::aggs::bucket::BUCKET_LIMIT;
use oss_reader::aggs::bucket::terms_collect::too_many_buckets;
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{Failure, SearchError};
use oss_reader::search::Hits;
use oss_rest::{JSON, Length, Response, RestError};

use super::{Answer, SearchService, ShardQuery, Stop, cancelled, send};

#[path = "coordinate_hybrid.rs"]
mod hybrid;
#[path = "coordinate_sorts.rs"]
mod sorting;
use sorting::{find_top_hits, sorts};
#[path = "coordinate_plan.rs"]
mod plan;
pub(super) use plan::routed;

/// A search to run once the response's buffers can be reserved: given the
/// `took` it reports and what grants a buffer.
type Run<'a> = dyn Fn(u64, &(dyn Fn(usize) -> io::Result<()> + Sync)) -> Result<Vec<u8>, SearchFailure<ShardError>>
    + 'a;

/// The shards a search visits: how many, and which when routing narrowed them.
#[derive(Clone, Copy)]
pub(super) struct Visit<'a> {
    pub(super) shards: usize,
    pub(super) only: Option<&'a [u32]>,
    /// The (index, shard) pairs of a search over several indexes, in merge
    /// order; `shards` is their count.
    pub(super) members: Option<&'a [(String, u32)]>,
    /// Asked before each shard is queried; none for a search that is never
    /// cancelled.
    pub(super) stop: Option<Stop<'a>>,
    /// What the plan read ahead of the opens; none, and each open reads all.
    pub(super) reads: Option<&'a super::plan::PlanReads>,
    /// Shards ruled out before the fan-out, reported as skipped.
    pub(super) skipped: usize,
}

/// A shard's error, as the text a failure lists.
#[derive(Debug)]
pub struct ShardError(Box<SearchError>);

impl fmt::Display for ShardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut body = Vec::new();
        // Writing to a vector cannot fail.
        let _ = self.0.write_body(&mut body);
        f.write_str(&String::from_utf8_lossy(&body))
    }
}

impl ShardError {
    /// The search error behind it.
    #[must_use]
    pub fn into_inner(self) -> Box<SearchError> {
        self.0
    }
}

/// An index's shards on this node, asked for their top `from + size`.
struct Local<'a, S: BlobStore + 'static> {
    service: &'a SearchService<S>,
    index: &'a str,
    source: SearchSource,
    reserve: &'a (dyn Fn(usize) -> io::Result<()> + Sync),
    /// The view and its id, when the shards are the ones it froze: the
    /// merge's shard `n` is then the view's `n`th shard.
    frozen: Option<(&'a PointInTime, &'a str)>,
    /// The shard numbers a routed search visits, in merge order: the merge's
    /// shard `n` is then the `n`th of them.
    only: Option<&'a [u32]>,
    /// The pairs a search over several indexes queries.
    members: Option<&'a [(String, u32)]>,
    /// Asked before each shard is queried.
    stop: Option<Stop<'a>>,
    /// What the plan read ahead of the opens.
    reads: Option<&'a super::plan::PlanReads>,
}

impl<S: BlobStore + 'static> Shards for Local<'_, S> {
    type Query = ShardQuery<S>;
    type Error = ShardError;

    fn index(&self, shard: usize) -> &str {
        self.members
            .and_then(|m| m.get(shard))
            .map_or(self.index, |(index, _)| index.as_str())
    }

    fn query(&self, shard: usize) -> Result<ShardQuery<S>, ShardError> {
        let _shard = oss_blob::cost::timed(oss_blob::cost::Part::Shard);
        if self.stop.is_some_and(|stop| stop()) {
            return Err(ShardError(cancelled()));
        }
        if let Some((view, id)) = self.frozen {
            let number = view.shards.get(shard).map_or(u32::MAX, |s| s.shard);
            return self
                .service
                .query_frozen_reserving(view, id, number, &self.source, self.reserve)
                .map_err(ShardError);
        }
        let (index, number) = match self.members.and_then(|m| m.get(shard)) {
            Some((index, number)) => (index.as_str(), *number),
            None => (
                self.index,
                self.only.map_or_else(
                    || u32::try_from(shard).unwrap_or(u32::MAX),
                    |only| only.get(shard).copied().unwrap_or(u32::MAX),
                ),
            ),
        };
        if let Some(budget) = self.reads.and_then(|r| r.unsearched(index, number)) {
            return Err(ShardError(super::cold_cap::not_searched(budget)));
        }
        let ahead = self
            .reads
            .map(|reads| reads.ahead(index, number))
            .unwrap_or_default();
        let meta = self
            .reads
            .and_then(|reads| reads.meta(index))
            .map(AsRef::as_ref);
        self.service
            .query_shard_planned(index, number, &self.source, self.reserve, ahead, meta)
            .map_err(ShardError)
    }

    fn hits<'q>(&self, query: &'q ShardQuery<S>) -> &'q Hits {
        &query.hits
    }

    fn set_scores(&self, query: &mut ShardQuery<S>, scores: &[f32]) {
        for (hit, score) in query.hits.hits.iter_mut().zip(scores) {
            hit.score = Some(*score);
        }
    }

    fn render(
        &self,
        _shard: usize,
        query: &ShardQuery<S>,
        positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, ShardError> {
        query
            .render(&self.service.node_id, positions, &mut |n| (self.reserve)(n))
            .map_err(render_error)
    }

    fn top_hits_window(&self, name: &str) -> Option<TopHitsWindow> {
        let spec = find_top_hits(&self.source.aggs, name)?;
        Some(TopHitsWindow {
            from: spec.from,
            size: spec.size,
            sorts: sorts(&spec.sort),
        })
    }

    fn render_top_hits(
        &self,
        _shard: usize,
        query: &ShardQuery<S>,
        result: &oss_reader::aggs::metric::top_hits::TopHitsResult,
        positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, ShardError> {
        query
            .render_top_hits(&self.service.node_id, result, positions, &mut |n| {
                (self.reserve)(n)
            })
            .map_err(render_error)
    }
}

/// The first `top_hits` named `name` among `aggs` or beneath them.
fn render_error(e: io::Error) -> ShardError {
    // ALLOC: error path; one box.
    ShardError(Box::new(SearchError::request(
        500,
        Failure::plain("exception", e.to_string()),
    )))
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Runs `source` over shards `0..shards` of `index` on this node and
    /// writes the merged response, `took_ms` being what it reports.
    /// `reserve` grants the buffers a hit's fields are read into.
    ///
    /// # Errors
    ///
    /// [`SearchFailure`]: every shard failed, the answers do not merge, or a
    /// shard could not write its part of the page.
    pub fn coordinate(
        &self,
        index: &str,
        shards: usize,
        source: &SearchSource,
        took_ms: u64,
        reserve: &(dyn Fn(usize) -> io::Result<()> + Sync),
    ) -> Result<Vec<u8>, SearchFailure<ShardError>> {
        self.coordinate_over(
            index,
            None,
            Visit {
                shards,
                only: None,
                members: None,
                stop: None,
                reads: None,
                skipped: 0,
            },
            source,
            took_ms,
            reserve,
        )
    }

    /// As [`Self::coordinate`], over the shards of the view `id` froze.
    ///
    /// # Errors
    ///
    /// As [`Self::coordinate`].
    pub fn coordinate_view(
        &self,
        view: &PointInTime,
        id: &str,
        source: &SearchSource,
        took_ms: u64,
        reserve: &(dyn Fn(usize) -> io::Result<()> + Sync),
    ) -> Result<Vec<u8>, SearchFailure<ShardError>> {
        self.coordinate_over(
            &view.index,
            Some((view, id)),
            Visit {
                shards: view.shards.len(),
                only: None,
                members: None,
                stop: None,
                reads: None,
                skipped: 0,
            },
            source,
            took_ms,
            reserve,
        )
    }

    fn coordinate_over(
        &self,
        index: &str,
        frozen: Option<(&PointInTime, &str)>,
        visit: Visit<'_>,
        source: &SearchSource,
        took_ms: u64,
        reserve: &(dyn Fn(usize) -> io::Result<()> + Sync),
    ) -> Result<Vec<u8>, SearchFailure<ShardError>> {
        let Visit {
            shards,
            only,
            members,
            stop,
            reads,
            skipped,
        } = visit;
        let fusion = self.hybrid_gate(index, source)?;
        let fused = fusion.as_ref().is_some_and(|f| !f.sorted);
        let params = Params {
            fusion,
            from: source.from,
            // A search pipeline's truncate_hits cuts the merge window, so the rows past it are never fetched; each shard is still asked for from + size.
            size: source
                .response_size_cap
                .map_or(source.size, |c| c.min(source.size)),
            // A fused page is ordered by its fused score; a sort by score alone adds nothing the merge could order by.
            sorts: if fused { None } else { sorts(&source.sort) },
            track_total_hits_up_to: source
                .track_total_hits
                .map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
            show_total: source.track_total_hits.is_some(),
            total_as_int: source.total_as_int,
            typed_keys: source.typed_keys,
            // ALLOC: one entry a pipeline aggregation, bounded by the request's.
            pipelines: source.pipelines.clone(),
            // ALLOC: one entry a `meta`, bounded by the request's.
            metas: source.metas.clone(),
            concurrency: shards.min(self.fanout_shards()),
            took_ms,
            skipped,
        };
        // Each shard keeps its own top `from + size`; the merge applies `from`.
        let mut per_shard = source.clone();
        if source.size != 0 || source.terminate_after == 0 {
            per_shard.size = source.from.saturating_add(source.size);
            per_shard.from = 0;
        }
        let local = Local {
            service: self,
            index,
            source: per_shard,
            reserve,
            frozen,
            only,
            members,
            stop,
            reads,
        };
        search(&local, shards, &params)
    }
}

/// What a search that failed answers.
pub(super) fn refusal(failure: SearchFailure<ShardError>) -> Box<SearchError> {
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

impl<S: BlobStore + 'static> SearchService<S> {
    /// Answers `source` over the `shards` shards of `index` as one response.
    pub(super) fn handle_sharded(
        &self,
        resp: &mut Response<'_>,
        index: &str,
        visit: Visit<'_>,
        source: &SearchSource,
        started: Instant,
    ) -> Result<(), RestError> {
        self.handle_sharded_with(resp, index, visit, source, started, &|bytes| bytes)
    }

    /// The merged response of `source` over the shards of `index`, as bytes.
    pub(super) fn coordinate_bytes(
        &self,
        index: &str,
        visit: Visit<'_>,
        source: &SearchSource,
        started: Instant,
    ) -> Result<Vec<u8>, super::Answer> {
        let held_buffers: Mutex<Vec<Reservation>> = Mutex::new(Vec::new());
        let reserve = |n: usize| {
            let grant = self
                .budget
                .try_reserve(Pool::RequestBodies, n)
                // ALLOC: error path; one box.
                .map_err(|_| io::Error::other("the request-body pool is full"))?;
            held_buffers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                // ALLOC: one entry a render.
                .push(grant);
            Ok(())
        };
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.coordinate_over(index, None, visit, source, took, &reserve)
            .map_err(|failure| super::Answer::Search(refusal(failure)))
    }

    /// [`Self::handle_sharded`], writing what `convert` makes of the merged
    /// response.
    pub(super) fn handle_sharded_with(
        &self,
        resp: &mut Response<'_>,
        index: &str,
        visit: Visit<'_>,
        source: &SearchSource,
        started: Instant,
        convert: &dyn Fn(Vec<u8>) -> Vec<u8>,
    ) -> Result<(), RestError> {
        self.respond(resp, started, source.profile, convert, &|took, reserve| {
            self.coordinate_over(index, None, visit, source, took, reserve)
        })
    }

    /// Answers `source` over the shards of the view `id` froze, as one
    /// response that names the view first, as a search of one shard of it
    /// does.
    pub(super) fn handle_view(
        &self,
        resp: &mut Response<'_>,
        view: &PointInTime,
        id: &str,
        source: &SearchSource,
        started: Instant,
    ) -> Result<(), RestError> {
        // The id is 22 characters of letters, digits, '-' and '_': it needs
        // no escaping.
        let name = |bytes: Vec<u8>| {
            let mut named =
                Vec::with_capacity(bytes.len().saturating_add(id.len()).saturating_add(12));
            named.extend_from_slice(b"{\"pit_id\":\"");
            named.extend_from_slice(id.as_bytes());
            named.extend_from_slice(b"\",");
            named.extend_from_slice(bytes.get(1..).unwrap_or_default());
            named
        };
        self.respond(resp, started, source.profile, &name, &|took, reserve| {
            self.coordinate_view(view, id, source, took, reserve)
        })
    }

    fn respond(
        &self,
        resp: &mut Response<'_>,
        started: Instant,
        profile: bool,
        convert: &dyn Fn(Vec<u8>) -> Vec<u8>,
        run: &Run<'_>,
    ) -> Result<(), RestError> {
        // The buffers each shard's hits take and its renders read into are
        // held until the response is written.
        let held_buffers: Mutex<Vec<Reservation>> = Mutex::new(Vec::new());
        let reserve = |n: usize| {
            let grant = self
                .budget
                .try_reserve(Pool::RequestBodies, n)
                // ALLOC: error path; one box.
                .map_err(|_| io::Error::other("the request-body pool is full"))?;
            held_buffers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                // ALLOC: one entry a render.
                .push(grant);
            Ok(())
        };
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match run(took, &reserve) {
            Ok(bytes) => {
                let bytes = convert(bytes);
                let bytes = super::profile::splice_if(profile, bytes);
                let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
                out.write_all(&bytes)?;
                out.flush()?;
                out.finish()
            }
            Err(failure) => send(resp, &refusal(failure)),
        }
    }
}
