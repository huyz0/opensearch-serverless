//! `GET|POST /{index}/_explain/{id}`: how one document scores against a
//! query, or why it does not match.
//!
//! Ported from `RestExplainAction`
//! (server/src/main/java/org/opensearch/rest/action/search/RestExplainAction.java)
//! at OpenSearch 3.10.0 for a body of `query` alone. The document's shard is
//! found from its id (or `routing`) as a routed search finds it, opened on
//! this node as a search opens it, and the document explained there: no
//! request crosses the transport.

use std::io::Write;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_reader::explain_api::explain_id;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::fetch::explain::write_node;
use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};

use super::multi::Targets;

#[cfg(feature = "writer")]
#[path = "search_published_get.rs"]
mod published_get;
#[path = "search_termvectors.rs"]
pub(super) mod termvectors;
use super::{Answer, SearchService, read_source, send, uri_query};

/// The URL parameters `_explain` takes.
const EXPLAIN_PARAMS: &[&str] = &[
    "_source",
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "routing",
    "preference",
];

/// The shard a document is on, opened, and whether the index has it alone.
type Routed<S> = (Arc<super::Held<S>>, bool);

/// The single-document error returned by TransportExplainAction and
/// TransportTermVectorsAction before looking up the document.
fn missing_routing(index: &str, id: &str) -> Answer {
    // ALLOC: error path, bounded index and document names.
    let error = oss_rest::Exception::new(
        "routing_missing_exception",
        format!("routing is required for [{index}]/[{id}]"),
    )
    .with_meta("index", oss_rest::Meta::Str(index.to_owned()))
    .with_meta("index_uuid", oss_rest::Meta::Str("_na_".to_owned()));
    Answer::Rest(RestError::exception(400, error))
}

/// The bytes one explanation and its answer are charged before it is
/// built: an explanation's tree is bounded by its query's.
const EXPLAIN_BYTES: usize = 64 * 1024;

const NOT_SUPPORTED: &str =
    "an _explain body takes only [query]; other keys are not supported by this node yet";

/// The routes of `_explain` on one document, by GET and POST.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let get = Arc::clone(&service);
    router
        .route(
            Method::Get,
            "/{index}/_explain/{id}",
            EXPLAIN_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| get.handle_explain(req, resp),
        )?
        .route(
            Method::Post,
            "/{index}/_explain/{id}",
            EXPLAIN_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle_explain(req, resp),
        )
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_explain`.
    pub fn handle_explain(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        match self.explain_answer(req, resp) {
            Ok(()) => Ok(()),
            Err(Answer::Rest(e)) => Err(e),
            Err(Answer::Search(e)) => send(resp, &e),
        }
    }

    fn explain_answer(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), Answer> {
        if req.param("_source").is_some_and(|value| value != "false") {
            return Err(Answer::Rest(RestError::illegal_argument(
                "fetching _source with _explain is not supported by this node yet",
            )));
        }
        let targets = self.resolve_targets(req).map_err(Answer::Rest)?;
        if !matches!(targets, Targets::One) {
            return Err(Answer::Rest(RestError::illegal_argument(
                "an _explain names one index, and this names several or none",
            )));
        }
        let view = self.security_view_for(req, "indices:data/read/explain")?;
        if view.as_ref().is_some_and(|view| view.query.is_some()) {
            return Err(Answer::Rest(RestError::exception(
                403,
                oss_rest::Exception::new(
                    "security_exception",
                    "explain is not served with document-level security because its scoring statistics are not filtered",
                ),
            )));
        }
        let mut source = read_source(req, view.as_ref(), self.lookup_docs())?;
        let (Some(index), Some(id)) = (req.path_param("index"), req.path_param("id")) else {
            return Err(Answer::Rest(RestError::illegal_argument(
                "_explain names an index and an id",
            )));
        };
        // ALLOC: the two names, short.
        let (index, id) = (index.into_owned(), id.into_owned());
        uri_query::apply(req, &mut source, true)?;
        let query_only = SearchSource {
            query: source.query.clone(),
            now_millis: source.now_millis,
            ..SearchSource::default()
        };
        if source != query_only {
            return Err(Answer::Rest(RestError::illegal_argument(NOT_SUPPORTED)));
        }
        // DLS views were refused above; enforce the remaining field rules.
        // Their visibility query is empty.
        let mut visible = SearchSource::default();
        super::scope::narrow(&mut visible, view.as_ref())?;
        super::scope::narrow(&mut source, view.as_ref())?;
        let routing = req.param("routing");
        // Held to the end of the explain, then the permit, if any, goes back.
        let _admitted = self.slots.get().and_then(|slots| slots.admit(&index));
        req.body().reserve(EXPLAIN_BYTES).map_err(Answer::Rest)?;
        oss_reader::explain_api::preflight(&source).map_err(|error| {
            Answer::Rest(RestError::exception(
                error.status,
                oss_rest::Exception::new(error.failure.kind, error.failure.reason),
            ))
        })?;
        let (shard, (held, fresh)) = self.document_shard(&index, Some(&id), routing.as_deref())?;
        let open = fresh.as_deref().unwrap_or(&held.shard);
        let found = explain_id(
            open,
            &index,
            (&source, visible.query.as_ref()),
            &id,
            held.pinned.as_deref(),
        )
        .map_err(|e| {
            Answer::Search(Box::new(SearchError::on_shard(
                e.status,
                e.failure,
                ShardFailure {
                    // ALLOC: error path; the index name.
                    index: index.clone(),
                    shard,
                    // ALLOC: error path; the node id.
                    node: self.node_id.clone(),
                },
            )))
        })?;
        match found {
            Some(explanation) => write_answer(resp, 200, &index, &id, Some(&explanation)),
            None => write_answer(resp, 404, &index, &id, None),
        }
        .map_err(Answer::Rest)
    }

    /// Recheck the mapping after any reopen. A cached shard count alone
    /// cannot tell us whether a recreated index still requires routing.
    fn document_shard(
        &self,
        index: &str,
        id: Option<&str>,
        routing: Option<&str>,
    ) -> Result<(u32, super::overlay::FreshHeld<S>), Answer> {
        let (shard, (held, single)) = self.held_for(index, id, routing)?;
        let (held, fresh) = self.fresh_held(held, single)?;
        let open = fresh.as_deref().unwrap_or(&held.shard);
        if routing.is_none() && open.meta.mapping.routing_required() {
            return Err(missing_routing(index, id.unwrap_or("null")));
        }
        Ok((shard, (held, fresh)))
    }

    /// The shard document `id` of `index` routes to with `routing`, as a
    /// write routes it (the id and the routing each one value), opened as a
    /// routed search opens it, and whether the index has that shard alone.
    #[cfg(feature = "coordinator")]
    fn held_for(
        &self,
        index: &str,
        document: Option<&str>,
        routing: Option<&str>,
    ) -> Result<(u32, Routed<S>), Answer> {
        use oss_cluster::routing::{DocumentRouting, IndexRouting};
        let mut reads = super::plan::PlanReads::default();
        let planned = self.plan_indexes(&[index], &mut reads)?;
        if routing.is_none()
            && reads
                .meta(index)
                .is_some_and(|m| m.mapping.routing_required())
        {
            return Err(missing_routing(index, document.unwrap_or("null")));
        }
        let id = document.unwrap_or("_artificial");
        let routed = match planned.first().map(|p| &p.shape) {
            None => Ok(None),
            Some(shape) => match shape.layout.clone() {
                Some(layout) => IndexRouting::Units(layout).shard_for(id, routing).map(Some),
                None if shape.shards < 2 => Ok(None),
                None => DocumentRouting::legacy_scaled(
                    shape.shards,
                    shape.partition,
                    shape.routing_shards,
                )
                .and_then(|r| r.shard_for(id, routing))
                .map(Some),
            },
        }
        .map_err(|e| {
            if matches!(e, oss_cluster::routing::RoutingError::RoutingMissing) {
                return missing_routing(index, document.unwrap_or("null"));
            }
            Answer::Rest(RestError::illegal_argument(format!(
                "the document [{id}] of [{index}] cannot be routed: {e:?}"
            )))
        })?;
        let (shard, single) = routed.map_or((0, true), |shard| (shard, false));
        let held = self.open_shard_ahead(index, shard, false, reads.ahead(index, shard))?;
        Ok((shard, (held, single)))
    }

    /// Without the coordinator, only an index of one shard is explained.
    #[cfg(not(feature = "coordinator"))]
    fn held_for(
        &self,
        index: &str,
        _id: Option<&str>,
        _routing: Option<&str>,
    ) -> Result<(u32, Routed<S>), Answer> {
        Ok((0, (self.shard(index)?, true)))
    }
}

/// Writes `_explain`'s answer: the index, the id, whether the document
/// matched, and its explanation when the document was found.
fn write_answer(
    resp: &mut Response<'_>,
    status: u16,
    index: &str,
    id: &str,
    explanation: Option<&lucene_search::Explanation>,
) -> Result<(), RestError> {
    let mut out = resp.start(status, Some(JSON), Length::Chunked, &[])?;
    out.write_all(b"{\"_index\":")?;
    write_json_str(&mut out, index)?;
    out.write_all(b",\"_id\":")?;
    write_json_str(&mut out, id)?;
    match explanation {
        Some(e) => {
            write!(out, ",\"matched\":{},\"explanation\":", e.matched)?;
            write_node(&mut out, e)?;
        }
        None => out.write_all(b",\"matched\":false")?,
    }
    out.write_all(b"}")?;
    out.flush()?;
    out.finish()
}
