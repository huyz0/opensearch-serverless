//! The `q` URL parameter of `_search` and `_count`.
//!
//! Ported from `RestActions.urlParamsToQueryBuilder` and `RestSearchAction.parseSearchSource`
//! (server/src/main/java/org/opensearch/rest/action/RestActions.java) at OpenSearch 3.10.0: the
//! text and its companions become one `query_string` query.

use oss_reader::dsl::uri_query::UriQuery;
use oss_reader::dsl::url_params::UrlParams;
use oss_reader::dsl::{Query, SearchSource};
use oss_rest::Request;

use super::scope::ReadView;
use super::{Answer, bad_request};

#[path = "search_route.rs"]
pub(crate) mod route;

/// Sets the source's query from `q` when the request has one. `keep_body_query` leaves a query the
/// body already gave.
pub(super) fn apply(
    req: &Request<'_>,
    source: &mut SearchSource,
    keep_body_query: bool,
) -> Result<(), Answer> {
    let Some(q) = req.param("q") else {
        return Ok(());
    };
    if keep_body_query && source.query.is_some() {
        return Ok(());
    }
    source.query = Some(build_q(req, &q)?);
    Ok(())
}

/// The Count URL query, available when the request has no decoded body.
pub(super) fn count_query(req: &mut Request<'_>) -> Result<Option<Query>, Answer> {
    if req.body().has_read_content() {
        return Ok(None);
    }
    req.param("q").map(|q| build_q(req, &q)).transpose()
}

/// Checks the Count URL parameters after the recognized parameters are parsed.
pub(super) fn check_count_query_params(req: &Request<'_>, uses_query: bool) -> Result<(), Answer> {
    const QUERY_PARAMS: &[&str] = &[
        "q",
        "df",
        "default_operator",
        "analyzer",
        "analyze_wildcard",
        "lenient",
    ];
    let excluded = if uses_query { &[] } else { QUERY_PARAMS };
    req.check_query_params(excluded).map_err(Answer::Rest)
}

fn build_q(req: &Request<'_>, q: &str) -> Result<Query, Answer> {
    let df = req.param("df");
    let operator = req.param("default_operator");
    let analyzer = req.param("analyzer");
    let wildcard = req.param("analyze_wildcard");
    let lenient = req.param("lenient");
    UriQuery {
        q,
        df: df.as_deref(),
        default_operator: operator.as_deref(),
        analyzer: analyzer.as_deref(),
        analyze_wildcard: wildcard.as_deref(),
        lenient: lenient.as_deref(),
    }
    .to_query()
    .map_err(bad_request)
}

/// The query parameters `_search` takes.
pub(super) const SEARCH_PARAMS: &[&str] = &[
    "size",
    "scroll",
    "from",
    "search_pipeline",
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "routing",
    "preference",
    "ignore_unavailable",
    "track_total_hits",
    "terminate_after",
    "explain",
    "version",
    "seq_no_primary_term",
    "track_scores",
    "_source",
    "_source_includes",
    "_source_excludes",
    "sort",
    "search_type",
    "rest_total_hits_as_int",
    "typed_keys",
    "include_named_queries_score",
    "allow_partial_activation",
    // Accepted and without effect: one serving path, no shard copies to tune.
    "timeout",
    "request_cache",
    "batched_reduce_size",
    "pre_filter_shard_size",
    "allow_partial_search_results",
    "ccs_minimize_roundtrips",
    "max_concurrent_shard_requests",
    "stats",
    "phase_took",
    "verbose_pipeline",
    "cancel_after_time_interval",
    "allow_no_indices",
    "ignore_throttled",
    "expand_wildcards",
];

/// The body and URL parameters of a `_search`, a `q` replacing the body's
/// query; the body as `recorded` already, when it was.
pub(super) fn read_search_source(
    req: &mut Request<'_>,
    view: Option<&ReadView>,
    docs: super::body::Docs<'_>,
    recorded: Option<oss_reader::dsl::Recorder>,
) -> Result<SearchSource, Answer> {
    let rec = match recorded {
        Some(rec) => rec,
        None => super::body::record_body(req)?,
    };
    read_search_source_recorded(req, &rec, view, docs)
}

/// [`read_search_source`] for a request whose view depends on what its body
/// names (a search of a point in time names its index only through the view):
/// the body is parsed once unchecked for `decide` to read, then again under
/// the view it answers.
pub(super) fn read_search_source_deciding(
    req: &mut Request<'_>,
    docs: super::body::Docs<'_>,
    recorded: Option<oss_reader::dsl::Recorder>,
    decide: impl FnOnce(&mut Request<'_>, &SearchSource) -> Result<Option<ReadView>, Answer>,
) -> Result<(SearchSource, Option<ReadView>), Answer> {
    let rec = match recorded {
        Some(rec) => rec,
        None => super::body::record_body(req)?,
    };
    let probe = super::body::parse_recorded_source(req, &rec, None, docs)?;
    let view = decide(req, &probe)?;
    drop(probe);
    let source = read_search_source_recorded(req, &rec, view.as_ref(), docs)?;
    Ok((source, view))
}

fn read_search_source_recorded(
    req: &mut Request<'_>,
    rec: &oss_reader::dsl::Recorder,
    view: Option<&ReadView>,
    docs: super::body::Docs<'_>,
) -> Result<SearchSource, Answer> {
    let mut source = super::body::parse_recorded_source(req, rec, view, docs)?;
    apply(req, &mut source, false)?;
    let track_total_hits = req.param("track_total_hits");
    let terminate_after = req.param("terminate_after");
    let timeout = req.param("timeout");
    let explain = req.param("explain");
    let version = req.param("version");
    let seq_no_primary_term = req.param("seq_no_primary_term");
    let track_scores = req.param("track_scores");
    let source_param = req.param("_source");
    let includes = req.param("_source_includes");
    let excludes = req.param("_source_excludes");
    let sort = req.param("sort");
    let search_type = req.param("search_type");
    let as_int = req.param("rest_total_hits_as_int");
    let typed = req.param("typed_keys");
    let named_scores = req.param("include_named_queries_score");
    let params = UrlParams {
        track_total_hits: track_total_hits.as_deref(),
        terminate_after: terminate_after.as_deref(),
        timeout: timeout.as_deref(),
        explain: explain.as_deref(),
        version: version.as_deref(),
        seq_no_primary_term: seq_no_primary_term.as_deref(),
        track_scores: track_scores.as_deref(),
        source: source_param.as_deref(),
        source_includes: includes.as_deref(),
        source_excludes: excludes.as_deref(),
        sort: sort.as_deref(),
        search_type: search_type.as_deref(),
        rest_total_hits_as_int: as_int.as_deref(),
        typed_keys: typed.as_deref(),
        include_named_queries_score: named_scores.as_deref(),
    };
    source.apply_url(&params).map_err(bad_request)?;
    stamp(&mut source);
    Ok(source)
}

/// Gives `source` the instant `now` means in its date math, unless it already has one (a
/// forwarded search carries its coordinator's). Taken once, where the request arrives, so every
/// shard and every item of the search reads the same instant.
pub(super) fn stamp(source: &mut SearchSource) {
    let now = source.now_millis.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    });
    source.set_now(now);
}
