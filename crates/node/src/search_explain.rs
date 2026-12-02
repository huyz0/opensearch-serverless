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
use super::{Answer, SearchService, read_source, send, uri_query};

/// The URL parameters `_explain` takes.
const EXPLAIN_PARAMS: &[&str] = &[
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "routing",
    "preference",
];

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
        let targets = self.resolve_targets(req).map_err(Answer::Rest)?;
        if !matches!(targets, Targets::One) {
            return Err(Answer::Rest(RestError::illegal_argument(
                "an _explain names one index, and this names several or none",
            )));
        }
        let view = self.security_view(req)?;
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
        super::scope::narrow(&mut source, view.as_ref())?;
        let routing = req.param("routing");
        let shards = self.shards_of(&index, routing.as_deref().unwrap_or(&id))?;
        req.body().reserve(EXPLAIN_BYTES).map_err(Answer::Rest)?;
        for (at, shard) in shards.iter().enumerate() {
            let held = if shards.len() == 1 && *shard == 0 {
                self.shard(&index)?
            } else {
                self.open_shard(&index, *shard, false)?
            };
            let (held, fresh) = self.fresh_held(held, shards.len() == 1)?;
            let open = fresh.as_deref().unwrap_or(&held.shard);
            let found =
                explain_id(open, &index, &source, &id, held.pinned.as_deref()).map_err(|e| {
                    Answer::Search(Box::new(SearchError::on_shard(
                        e.status,
                        e.failure,
                        ShardFailure {
                            // ALLOC: error path; the index name.
                            index: index.clone(),
                            shard: *shard,
                            // ALLOC: error path; the node id.
                            node: self.node_id.clone(),
                        },
                    )))
                })?;
            let last = at.saturating_add(1) == shards.len();
            match found {
                Some(explanation) => {
                    return write_answer(resp, 200, &index, &id, Some(&explanation))
                        .map_err(Answer::Rest);
                }
                None if last => {
                    return write_answer(resp, 404, &index, &id, None).map_err(Answer::Rest);
                }
                None => {}
            }
        }
        write_answer(resp, 404, &index, &id, None).map_err(Answer::Rest)
    }

    /// The shards a document of `index` routed by `routing` may be on: the
    /// one it routes to, or a routing partition's.
    #[cfg(feature = "coordinator")]
    fn shards_of(&self, index: &str, routing: &str) -> Result<Vec<u32>, Answer> {
        let mut reads = super::plan::PlanReads::default();
        let (count, only) = self.shard_plan(index, Some(routing), &mut reads)?;
        // ALLOC: one entry a shard the document may be on: one, or a partition's.
        Ok(only.unwrap_or_else(|| if count == 0 { Vec::new() } else { vec![0] }))
    }

    /// Without the coordinator, only an index of one shard is explained.
    #[cfg(not(feature = "coordinator"))]
    fn shards_of(&self, _index: &str, _routing: &str) -> Result<Vec<u32>, Answer> {
        // ALLOC: one entry.
        Ok(vec![0])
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
