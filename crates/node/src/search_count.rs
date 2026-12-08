//! `GET|POST /{index}/_count`: how many documents match a query.
//!
//! Ported from `RestCountAction`
//! (server/src/main/java/org/opensearch/rest/action/search/RestCountAction.java)
//! at OpenSearch 3.10.0 for a body of `query` alone. The count is the
//! total of the search of that query with no hits, answered with the
//! search's own `_shards` object. A cutoff stops each shard independently.
//! A sharded index counts through the
//! coordinator's merge as a search does.

#[cfg(feature = "coordinator")]
use std::time::Instant;

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
#[cfg(feature = "coordinator")]
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::search::{hits_bytes_at_effort, search_at_effort};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use std::sync::Arc;

use super::body::{parse_recorded_count_source, record_body};
use super::multi::Targets;
use super::{Answer, SearchService, send, uri_query};

#[path = "search_count/termination.rs"]
mod termination;
use termination::{min_score_param, terminate_after_param, termination_field};

#[cfg(feature = "coordinator")]
#[path = "search_count/cat.rs"]
mod cat;
#[cfg(feature = "coordinator")]
#[path = "search_count/global.rs"]
mod global;

/// The URL parameters `_count` takes.
const COUNT_PARAMS: &[&str] = &[
    "index",
    "min_score",
    "terminate_after",
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "routing",
    "preference",
    "ignore_unavailable",
    "allow_no_indices",
    "ignore_throttled",
    "expand_wildcards",
];

/// The routes of `_count` on one index, by GET and POST, and of
/// `_cat/count`.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    #[cfg(feature = "coordinator")]
    let router = {
        let mut router = router;
        for path in ["/_cat/count", "/_cat/count/{index}"] {
            let cat = Arc::clone(&service);
            router = router.route_with_deferred_query_params(
                Method::Get,
                path,
                cat::CAT_COUNT_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    cat.handle_cat_count(req, resp)
                },
            )?;
        }
        for method in [Method::Get, Method::Post] {
            let count = Arc::clone(&service);
            router = router.route_with_deferred_query_params(
                method,
                "/_count",
                COUNT_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| count.handle_count(req, resp),
            )?;
        }
        router
    };
    // `_explain` reads one document as a count reads its index.
    let router = super::explain::routes(router, Arc::clone(&service))?;
    let router = super::explain::termvectors::routes(router, &service)?;
    let get = Arc::clone(&service);
    router
        .route_with_deferred_query_params(
            Method::Get,
            "/{index}/_count",
            COUNT_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| get.handle_count(req, resp),
        )?
        .route_with_deferred_query_params(
            Method::Post,
            "/{index}/_count",
            COUNT_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle_count(req, resp),
        )
}

/// What a count answers when every index it named is unavailable and
/// `ignore_unavailable` is set.
const NO_COUNT: &[u8] =
    br#"{"count":0,"_shards":{"total":0,"successful":0,"skipped":0,"failed":0}}"#;
const NO_COUNT_WITH_CUTOFF: &[u8] =
    br#"{"terminated_early":null,"count":0,"_shards":{"total":0,"successful":0,"skipped":0,"failed":0}}"#;

fn count_options(
    req: &Request<'_>,
    read_cutoffs: bool,
    uses_url_query: bool,
) -> Result<(Option<f32>, u64), Answer> {
    let cutoffs = if read_cutoffs {
        (
            min_score_param(req).map_err(Answer::Rest)?,
            terminate_after_param(req).map_err(Answer::Rest)?,
        )
    } else {
        (None, 0)
    };
    uri_query::check_count_query_params(req, uses_url_query)?;
    Ok(cutoffs)
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Counts `source` over the shards of `indexes`.
    #[cfg(feature = "coordinator")]
    fn count_many(
        &self,
        req: &Request<'_>,
        indexes: &[String],
        source: &SearchSource,
        started: Instant,
    ) -> Result<Vec<u8>, Answer> {
        let asked = super::uri_query::route::Asked::of(req).map_err(Answer::Rest)?;
        let (members, reads) = self.members_of(indexes, asked.route())?;
        let visit = super::coordinate::Visit {
            shards: members.len(),
            only: None,
            members: Some(&members),
            stop: None,
            reads: Some(&reads),
            skipped: 0,
        };
        let first = indexes.first().map_or("", String::as_str);
        self.coordinate_bytes(first, visit, source, started)
            .map(|bytes| count_of_search(&bytes, source.terminate_after))
    }

    /// Handles one `_count`.
    pub fn handle_count(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        match self.count_body(req, true)? {
            Ok(body) => resp.send(200, JSON, &body),
            Err(e) => send(resp, &e),
        }
    }

    /// The `_count` answer of `req` as its JSON body, or the search
    /// failure to answer instead.
    pub(super) fn count_body(
        &self,
        req: &mut Request<'_>,
        read_cutoffs: bool,
    ) -> Result<Result<Vec<u8>, Box<SearchError>>, RestError> {
        match self.count_answer(req, read_cutoffs) {
            Ok(body) => Ok(Ok(body)),
            Err(Answer::Rest(e)) => Err(e),
            Err(Answer::Search(e)) => Ok(Err(e)),
        }
    }

    fn count_answer(&self, req: &mut Request<'_>, read_cutoffs: bool) -> Result<Vec<u8>, Answer> {
        self.narrow_forbidden(req)?;
        let deferred = self.deferred(req);
        let rec = record_body(req)?;
        let url_query = uri_query::count_query(req)?;
        let global = match (req.path_param("index"), req.param("index")) {
            (Some(_), _) => false,
            (None, Some(index)) if !matches!(index.as_ref(), "" | "_all" | "*") => {
                req.body().reserve(index.len()).map_err(Answer::Rest)?;
                req.rename_path_param("index", index.into_owned());
                false
            }
            _ => {
                req.body().reserve(1).map_err(Answer::Rest)?;
                req.rename_path_param("index", "*".to_owned());
                true
            }
        };
        #[cfg(feature = "coordinator")]
        let options = global.then(|| global::GlobalOptions::of(req)).transpose()?;
        let (min_score, terminate_after) =
            match count_options(req, read_cutoffs, url_query.is_some()) {
                Ok(options) => options,
                Err(error) => {
                    // Syntax errors in the query take precedence, but a rejected
                    // request never rewrites an indexed query by fetching its document.
                    let view = self.security_view(req)?;
                    return match parse_recorded_count_source(
                        req,
                        &rec,
                        view.as_ref(),
                        super::body::Docs::SyntaxOnly,
                    ) {
                        Err(Answer::Search(e)) if e.status == 404 => Err(error),
                        Err(body_error) => Err(body_error),
                        Ok(_) => Err(error),
                    };
                }
            };
        let targets = if global {
            Targets::Nothing
        } else {
            self.resolve_for(req, deferred).map_err(Answer::Rest)?
        };
        #[cfg(feature = "coordinator")]
        let started = Instant::now();
        let view = self.security_view(req)?;
        let mut source = parse_recorded_count_source(req, &rec, view.as_ref(), self.lookup_docs())?;
        drop(rec);
        let Some(index) = req.path_param("index") else {
            return Err(Answer::Rest(RestError::illegal_argument(
                "_count without an index is not supported by this node yet",
            )));
        };
        if let Some(query) = url_query {
            source.query = Some(query);
        }
        // Held until the count is built; a request processor may narrow
        // it. No index's default pipeline runs over several indexes.
        let _pipeline = if matches!(targets, Targets::One) {
            self.run_item_pipeline(&index, &mut source)?
        } else {
            None
        };
        source.min_score = min_score;
        source.size = 0;
        source.terminate_after = terminate_after;
        source.track_total_hits = Some(u64::from(i32::MAX.cast_unsigned()));
        super::scope::narrow(&mut source, view.as_ref())?;
        #[cfg(feature = "coordinator")]
        if let Some(options) = options {
            return self.count_global(req, &source, options, started);
        }
        #[cfg(not(feature = "coordinator"))]
        if global {
            return Err(Answer::Rest(RestError::illegal_argument(
                "a deployment-wide count needs the coordinator role",
            )));
        }
        if matches!(targets, Targets::Nothing) {
            // ALLOC: one short answer.
            let answer = if terminate_after == 0 {
                NO_COUNT
            } else {
                NO_COUNT_WITH_CUTOFF
            };
            return Ok(answer.to_vec());
        }
        if let Targets::Many(indexes) = &targets {
            #[cfg(feature = "coordinator")]
            return self.count_many(req, indexes, &source, started);
            #[cfg(not(feature = "coordinator"))]
            {
                let _ = indexes;
                return Err(Answer::Rest(RestError::illegal_argument(
                    "a count over several indexes needs the coordinator role",
                )));
            }
        }
        #[cfg(feature = "coordinator")]
        let mut reads = super::plan::PlanReads::default();
        #[cfg(feature = "coordinator")]
        match self.asked_plan(&index, req, &mut reads) {
            Ok((shards, only)) if shards > 1 || only.is_some() => {
                return self
                    .coordinate_bytes(
                        &index,
                        super::coordinate::Visit {
                            shards,
                            only: only.as_deref(),
                            members: None,
                            stop: None,
                            reads: Some(&reads),
                            skipped: 0,
                        },
                        &source,
                        started,
                    )
                    .map(|bytes| count_of_search(&bytes, source.terminate_after));
            }
            Ok(_) => {}
            Err(e) => return Err(e),
        }
        #[cfg(feature = "coordinator")]
        let ahead = reads.ahead(&index, 0);
        #[cfg(not(feature = "coordinator"))]
        let ahead = oss_reader::ReadAhead::default();
        let held = self.open_shard_ahead(&index, 0, true, ahead)?;
        let (held, view) = self.fresh_held(held, true)?;
        let shard = view.as_deref().unwrap_or(&held.shard);
        #[cfg(feature = "coordinator")]
        let meta = reads.meta(&index).map(AsRef::as_ref);
        #[cfg(not(feature = "coordinator"))]
        let meta = None;
        let effort = self
            .index_effort(&index, shard, &source, meta, true)
            .map_err(|e| {
                Answer::Rest(RestError::breaker(
                    &e,
                    "request_bodies",
                    "<knn_settings>",
                    false,
                ))
            })?;
        req.body()
            .reserve(hits_bytes_at_effort(&source, shard, effort))
            .map_err(Answer::Rest)?;
        let analyzer = Analyzer::standard(None);
        let hits = match search_at_effort(
            shard,
            &index,
            &source,
            &analyzer,
            held.pinned.as_deref(),
            effort,
        ) {
            Ok(hits) => hits,
            Err(e) => {
                let shard_failure = ShardFailure {
                    // ALLOC: error path; the index name.
                    index: index.clone().into_owned(),
                    shard: 0,
                    // ALLOC: error path; the node id.
                    node: self.node_id.clone(),
                };
                return Err(Answer::Search(Box::new(SearchError::on_shard(
                    e.status,
                    e.failure,
                    shard_failure,
                ))));
            }
        };
        let termination = termination_field(
            terminate_after,
            Some(hits.terminated_early.unwrap_or(false)),
        );
        // ALLOC: one short answer.
        Ok(format!(
            "{{{termination}\"count\":{},\"_shards\":{{\"total\":1,\"successful\":1,\"skipped\":0,\"failed\":0}}}}",
            hits.total
        )
        .into_bytes())
    }
}

/// The `_count` answer for a search response: its exact total and its
/// `_shards` object, copied as the search wrote it.
#[cfg(feature = "coordinator")]
fn count_of_search(response: &[u8], terminate_after: u64) -> Vec<u8> {
    const TOTAL: &[u8] = b"\"hits\":{\"total\":{\"value\":";
    const SHARDS: &[u8] = b"\"_shards\":";
    let total = find(response, TOTAL).map(|at| {
        response
            .get(at.saturating_add(TOTAL.len())..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .copied()
            .collect::<Vec<u8>>()
    });
    let shards = find(response, SHARDS).and_then(|at| {
        let from = at.saturating_add(SHARDS.len());
        object_len(response.get(from..)?).and_then(|n| response.get(from..from.saturating_add(n)))
    });
    const EARLY: &[u8] = b"\"terminated_early\":";
    let terminated = find(response, EARLY)
        .and_then(|at| response.get(at.saturating_add(EARLY.len())..))
        .and_then(|tail| {
            if tail.starts_with(b"true") {
                Some(true)
            } else if tail.starts_with(b"false") {
                Some(false)
            } else {
                None
            }
        });
    // ALLOC: one answer, a cutoff flag, a count and a `_shards` object.
    let mut out = Vec::new();
    out.push(b'{');
    out.extend_from_slice(termination_field(terminate_after, terminated).as_bytes());
    out.extend_from_slice(b"\"count\":");
    out.extend_from_slice(total.as_deref().unwrap_or(b"0"));
    out.extend_from_slice(b",\"_shards\":");
    out.extend_from_slice(shards.unwrap_or(b"{}"));
    out.push(b'}');
    out
}

#[cfg(feature = "coordinator")]
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The length of the JSON object at the front of `bytes`, strings and
/// escapes honoured.
#[cfg(feature = "coordinator")]
fn object_len(bytes: &[u8]) -> Option<usize> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (at, b) in bytes.iter().enumerate() {
        if in_string {
            match (escaped, *b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match *b {
            b'"' => in_string = true,
            b'{' => depth = depth.saturating_add(1),
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(at.saturating_add(1));
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(all(test, feature = "coordinator"))]
mod tests {
    use super::object_len;

    #[test]
    fn an_object_ends_at_its_matching_brace() {
        assert_eq!(object_len(b"{}rest"), Some(2));
        assert_eq!(object_len(br#"{"a":{"b":1},"c":2}tail"#), Some(19));
        assert_eq!(object_len(b"{"), None);
        assert_eq!(object_len(b""), None);
    }

    #[test]
    fn braces_inside_strings_do_not_count() {
        let object = br#"{"a":"}{","b":1}"#;
        let mut bytes = object.to_vec();
        bytes.extend_from_slice(b"}tail");
        assert_eq!(object_len(&bytes), Some(object.len()));
    }

    #[test]
    fn an_escaped_quote_does_not_end_a_string() {
        let object = br#"{"a":"x\"}y","b":"\\"}"#;
        let mut bytes = object.to_vec();
        bytes.extend_from_slice(b"}tail");
        assert_eq!(object_len(&bytes), Some(object.len()));
    }

    #[test]
    fn an_object_with_no_end_has_no_length() {
        assert_eq!(object_len(br#"{"a":"}"#), None);
        assert_eq!(object_len(br#"{"a":{"b":1}"#), None);
    }
}
