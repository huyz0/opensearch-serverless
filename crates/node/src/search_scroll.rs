//! Scroll over a point in time: `?scroll=` on `/{index}/_search` freezes the
//! index as a view, and each page reads one frozen shard after the last
//! `_seq_no` it returned there. The scroll id carries the view, where the
//! scroll is and the body, so no node holds a scroll and a page writes no
//! blob unless the view's deadline is moved
//! ([spec](../../../docs/specs/scroll/SPEC.md)).
//!
//! Ported in shape from `RestSearchAction`'s `scroll` parameter,
//! `RestSearchScrollAction` and `RestClearScrollAction`
//! (server/src/main/java/org/opensearch/rest/action/search/) at OpenSearch
//! 3.10.0: their routes, parameters and answer keys.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_format::{PointInTime, tag_view};
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::search::{hits_bytes_at_effort, search_at_effort};
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};

use super::scope::ReadView;
use super::scroll_id::{MAX_BODY_BYTES, ScrollState};
use super::scroll_request::{asks_dfs, cannot_parse, flag, page_source, read_body, scroll_request};
use super::uri_query::route::preferred;
use super::{Answer, SearchService, frozen, send};
use crate::route_util::continuation::{Placed, cleared, one_elsewhere, place_or_send};
use crate::time_value::{MAX_KEEP_ALIVE_MILLIS, time_millis};

#[path = "search_scroll_page.rs"]
mod page;

/// What freezes an index for a scroll and releases the view after.
pub trait ScrollViews: Send + Sync {
    /// Freezes `index` as a view that lives `keep_alive` milliseconds, of
    /// only the shards `only` names when it names some.
    ///
    /// # Errors
    ///
    /// What a create of a point in time is refused with.
    fn capture(
        &self,
        req: &mut Request<'_>,
        index: &str,
        keep_alive: u64,
        only: Option<&[u32]>,
    ) -> Result<PointInTime, RestError>;

    /// Releases the views `ids` names, answering how many there were.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    fn release(&self, req: &mut Request<'_>, ids: &[String]) -> Result<usize, RestError>;
}

/// The URL parameters of a search a scroll refuses: each shapes the search,
/// and a later page has only the body to go on. Put them in the body.
const SHAPING: &[&str] = &[
    "from",
    "search_pipeline",
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "routing",
    "terminate_after",
    "explain",
    "version",
    "seq_no_primary_term",
    "track_scores",
    "_source",
    "_source_includes",
    "_source_excludes",
    "sort",
    "typed_keys",
    "include_named_queries_score",
];

/// The parameters of a next page and of a clear.
const SCROLL_PARAMS: &[&str] = &["scroll", "scroll_id", "rest_total_hits_as_int"];

/// The most scroll ids one clear names.
const MAX_CLEARED: usize = 100;

fn illegal(reason: impl Into<String>) -> Answer {
    Answer::Rest(RestError::illegal_argument(reason))
}

fn keep_alive(value: &str) -> Result<u64, Answer> {
    let millis = time_millis("scroll", value).map_err(Answer::Rest)?;
    if millis > MAX_KEEP_ALIVE_MILLIS {
        return Err(illegal(
            "[scroll] may be at most 1h; a scroll pins a commit's files for as long as it lives",
        ));
    }
    Ok(millis)
}

fn answer(resp: &mut Response<'_>, result: Result<(), Answer>) -> Result<(), RestError> {
    match result {
        Ok(()) => Ok(()),
        Err(Answer::Rest(e)) => Err(e),
        Err(Answer::Search(e)) => send(resp, &e),
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn capture_scroll_effort(
    state: &mut ScrollState,
    source: &SearchSource,
    meta: &oss_reader::IndexMeta,
) -> oss_reader::knn::SearchEffort {
    if let Some(effort) = state.effort {
        return effort.into();
    }
    let effort = if oss_reader::knn::needs_index_effort(source, &meta.mapping) {
        oss_reader::knn::index_effort(&meta.settings)
    } else {
        None
    };
    state.effort = Some(effort);
    effort.into()
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs what freezes an index for a scroll. False when one is
    /// installed already.
    pub fn set_scroll_views(&self, views: Arc<dyn ScrollViews>) -> bool {
        self.scroll.set(views).is_ok()
    }

    /// `/{index}/_search?scroll=`: freezes the index, counts its matches and
    /// answers the first page.
    pub(super) fn scroll_start(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        keep: &str,
    ) -> Result<(), RestError> {
        let started = Instant::now();
        let result = self.start(req, resp, keep, started);
        answer(resp, result)
    }

    fn start(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        keep: &str,
        started: Instant,
    ) -> Result<(), Answer> {
        let keep_alive = keep_alive(keep)?;
        let Some(index) = req.path_param("index") else {
            return Err(illegal(
                "a scroll here reads one index: name it, as /{index}/_search?scroll=",
            ));
        };
        if index.contains([',', '*', '?']) {
            // ALLOC: error path; the name.
            return Err(illegal(format!(
                "a scroll here reads one index, and [{index}] names several; scroll each"
            )));
        }
        if let Some(name) = SHAPING.iter().find(|name| req.param(name).is_some()) {
            // ALLOC: error path; the name.
            return Err(illegal(format!(
                "[{name}] cannot be used with scroll as a URL parameter here; put it in the body"
            )));
        }
        let dfs = asks_dfs(req)?;
        let size = match req.param("size") {
            Some(v) => Some(
                v.parse::<u32>()
                    .map_err(|_| illegal(format!("[size] must be a number, not [{v}]")))?,
            ),
            None => None,
        };
        let as_int = flag(req, "rest_total_hits_as_int");
        let only = preferred(req.param("preference").as_deref()).map_err(Answer::Rest)?;
        let Some(views) = self.scroll.get() else {
            return Err(illegal("scroll is not supported by this node"));
        };
        let view = self.scroll_view(req)?;
        let body = read_body(
            req,
            MAX_BODY_BYTES,
            "a scroll's search body may be at most 16KiB here: it travels in the scroll id",
        )
        .map_err(Answer::Rest)?;
        let mut state = ScrollState {
            // ALLOC: one view id, filled in once captured.
            view: String::new(),
            ordinal: 0,
            after: None,
            total: 0,
            keep_alive,
            size: 0,
            as_int,
            now: now_millis(),
            body,
            effort: None,
        };
        // Checked before the view is taken, so a refused body freezes nothing.
        let source = page_source(req, view.as_ref(), &state, size)?;
        state.size = u32::try_from(source.size).unwrap_or(u32::MAX);
        if self.pipeline_id(None, &source, Some(&index))?.is_some() {
            return Err(illegal(
                "a scroll here runs no search pipeline, and this index has a default one; search it without scroll",
            ));
        }
        let pit = views
            .capture(req, &index, keep_alive, only.as_deref())
            .map_err(Answer::Rest)?;
        // The view's id as a client holds it: tagged with the cluster that
        // holds the view, where ids carry one.
        state.view = tag_view(&pit.id, req.continuation_tag().as_deref());
        let first = if dfs && pit.shards.len() > 1 {
            Err(illegal(oss_reader::dsl::url_params::DFS_OVER_SHARDS))
        } else {
            Ok(())
        };
        let first = first
            .and_then(|()| self.count(req, &pit, &source, &mut state))
            .and_then(|()| self.page(req, resp, &pit, &source, state, started));
        if first.is_err() {
            // The view is released: no id names it. Best effort, as the answer
            // is the failure.
            // ALLOC: error path; one id.
            let _ = views.release(req, &[pit.id]);
        }
        first
    }

    /// The matches of every shard of `pit`, counted into `state`.
    fn count(
        &self,
        req: &mut Request<'_>,
        pit: &PointInTime,
        source: &SearchSource,
        state: &mut ScrollState,
    ) -> Result<(), Answer> {
        let mut counting = source.clone();
        counting.size = 0;
        counting.sort.clear();
        counting.track_total_hits = Some(u64::MAX);
        let analyzer = lucene_analysis::Analyzer::standard(None);
        let vector_query = source.query.as_ref().is_some_and(oss_reader::knn::any);
        for frozen in &pit.shards {
            let held = self.open_frozen(pit, frozen.shard, &pit.id)?;
            let effort = if vector_query {
                capture_scroll_effort(state, source, &held.shard.meta)
            } else {
                oss_reader::knn::SearchEffort::Legacy
            };
            let need = hits_bytes_at_effort(&counting, &held.shard, effort);
            req.body().reserve(need).map_err(Answer::Rest)?;
            let hits = search_at_effort(
                &held.shard,
                &pit.index,
                &counting,
                &analyzer,
                held.pinned.as_deref(),
                effort,
            );
            let total = hits.map(|hits| hits.total);
            req.body().release(need);
            let total = total.map_err(|e| self.shard_failed(pit, frozen.shard, e))?;
            state.total = state.total.saturating_add(total);
        }
        if vector_query {
            state.effort.get_or_insert(None);
        }
        Ok(())
    }

    fn shard_failed(
        &self,
        pit: &PointInTime,
        shard: u32,
        e: oss_reader::search::ShardError,
    ) -> Answer {
        let failure = ShardFailure {
            // ALLOC: error path; the index name.
            index: pit.index.clone(),
            shard,
            // ALLOC: error path; the node id.
            node: self.node_id.clone(),
        };
        // ALLOC: error path; one box.
        Answer::Search(Box::new(SearchError::on_shard(
            e.status, e.failure, failure,
        )))
    }

    /// The security view of a scroll's request. A field hidden or masked
    /// from the caller refuses the scroll, as it refuses a point in time.
    fn scroll_view(&self, req: &Request<'_>) -> Result<Option<ReadView>, Answer> {
        let view = self.security_view(req)?;
        if view
            .as_ref()
            .is_some_and(|v| !v.include.is_empty() || !v.hidden.is_empty() || !v.masked.is_empty())
        {
            return Err(Answer::Rest(RestError::simple(
                403,
                "no permissions for [indices:data/read/scroll] with the field-level security applied",
            )));
        }
        Ok(view)
    }

    /// `GET|POST /_search/scroll`: the next page of the scroll an id names.
    fn scroll_next(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let started = Instant::now();
        let result = self.next(req, resp, started);
        answer(resp, result)
    }

    fn next(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        started: Instant,
    ) -> Result<(), Answer> {
        let (ids, keep, body) = scroll_request(req)?;
        let [id] = ids.as_slice() else {
            return Err(illegal("a next page names one [scroll_id]"));
        };
        let mut state = ScrollState::decode(id).ok_or_else(cannot_parse)?;
        if let Some(keep) = keep {
            state.keep_alive = keep_alive(&keep)?;
        }
        // Placed by the view's tag before any read: another cluster's view
        // is read there.
        let own = match place_or_send(req, resp, &state.view, body).map_err(Answer::Rest)? {
            Placed::Here(own) => own,
            Placed::Missing => return Err(frozen::missing(&state.view)),
            Placed::Sent => return Ok(()),
        };
        let pit = self.read_view(req, own, Some(state.keep_alive), true)?;
        // The caller is scoped against the view's index, as a search of it is.
        // ALLOC: one index name a page.
        req.rename_path_param("index", pit.index.clone());
        let view = self.scroll_view(req)?;
        // Held to the end of the page, then the permit, if any, goes back.
        let _admitted = self.slots.get().and_then(|slots| slots.admit(&pit.index));
        let source = page_source(req, view.as_ref(), &state, Some(state.size))?;
        self.page(req, resp, &pit, &source, state, started)
    }

    /// `DELETE /_search/scroll`: releases the views the ids name.
    fn scroll_clear(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let result = self.clear(req, resp);
        answer(resp, result)
    }

    fn clear(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), Answer> {
        let (ids, _, body) = scroll_request(req)?;
        if ids.iter().any(|id| id == "_all") {
            return Err(Answer::Rest(RestError::exception(
                501,
                oss_rest::Exception::new(
                    "unsupported_scroll",
                    "clearing every scroll is not supported here: no node keeps a list of them; name the ids",
                ),
            )));
        }
        if ids.len() > MAX_CLEARED {
            // ALLOC: error path; one message.
            return Err(illegal(format!(
                "a clear names at most {MAX_CLEARED} scroll ids"
            )));
        }
        let Some(scroll) = self.scroll.get() else {
            return Err(illegal("scroll is not supported by this node"));
        };
        // ALLOC: one view id a scroll id, at most MAX_CLEARED.
        let views = (ids.iter().map(|id| ScrollState::decode(id).map(|s| s.view)))
            .collect::<Option<Vec<String>>>()
            .ok_or_else(cannot_parse)?;
        // One other cluster's scrolls are sent there, its answer relayed;
        // several clusters' are cleared each there, one question a cluster.
        if let Some(tag) = one_elsewhere(req, &views).map_err(Answer::Rest)? {
            return req.send_on(resp, &tag, body).map_err(Answer::Rest);
        }
        let (freed, asked) = cleared(req, (&ids, views), |req, views| scroll.release(req, views))
            .map_err(Answer::Rest)?;
        let status = if freed == 0 { 404 } else { 200 };
        let mut out = resp
            .start(status, Some(JSON), Length::Chunked, &[])
            .map_err(Answer::Rest)?;
        let io = |e: std::io::Error| Answer::Rest(RestError::from(e));
        write!(out, "{{\"succeeded\":{asked},\"num_freed\":{freed}}}").map_err(io)?;
        out.flush().map_err(io)?;
        out.finish().map_err(Answer::Rest)
    }
}

/// The scroll routes beside `_search`.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_search/scroll", "/_search/scroll/{scroll_id}"] {
        for method in [Method::Get, Method::Post] {
            let s = Arc::clone(&service);
            router = router.route(
                method,
                path,
                SCROLL_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| s.scroll_next(req, resp),
            )?;
        }
        let s = Arc::clone(&service);
        router = router.route(
            Method::Delete,
            path,
            &["scroll_id"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| s.scroll_clear(req, resp),
        )?;
    }
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopened_scroll_keeps_the_effort_used_to_count_its_hits() {
        let mapping = oss_reader::SharedMapping::from_json(
            r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"lucene","name":"hnsw"}}}}"#,
        )
        .unwrap();
        let source = oss_reader::dsl::parse_chunks([
            br#"{"query":{"knn":{"v":{"vector":[1,2,3],"k":3}}}}"#.as_slice(),
        ])
        .unwrap();
        let settings = |value| {
            oss_format::ClusterSettings::parse(
                format!(r#"{{"index.knn.algo_param.ef_search":{value}}}"#).as_bytes(),
            )
            .unwrap()
        };
        let mut meta = oss_reader::IndexMeta {
            uuid: "index-uuid".to_owned(),
            number_of_shards: 1,
            layout: None,
            mapping: Arc::new(mapping),
            settings: settings(32),
            on_disks: false,
            analysis: Default::default(),
        };
        let mut state = ScrollState {
            view: "view".to_owned(),
            ordinal: 0,
            after: None,
            total: 3,
            keep_alive: 60_000,
            size: 1,
            as_int: false,
            now: 0,
            body: Vec::new(),
            effort: None,
        };
        let legacy = ScrollState::decode(&state.encode()).unwrap();
        assert_eq!(
            legacy.effort_for_page(),
            oss_reader::knn::SearchEffort::Legacy
        );
        assert_eq!(
            capture_scroll_effort(&mut state, &source, &meta),
            Some(32).into()
        );
        let state = ScrollState::decode(&state.encode()).unwrap();
        meta.settings = settings(1_024);
        assert_eq!(oss_reader::knn::index_effort(&meta.settings), Some(1_024));
        assert_eq!(state.effort_for_page(), Some(32).into());
        assert_eq!(
            legacy.effort_for_page(),
            oss_reader::knn::SearchEffort::Legacy
        );
    }
}
