//! `GET|POST /{index}/_termvectors[/{id}]`: a document's terms, positions
//! and offsets, with the shard's field and term statistics.
//!
//! Follows `RestTermVectorsAction` and `TermVectorsResponse#toXContent`
//! (server/src/main/java/org/opensearch/) at OpenSearch 3.10.0
//! ([termvectors](../../../docs/specs/termvectors/SPEC.md)). No field here
//! stores term vectors, so each is computed from `_source` as stock
//! computes one for a field that stores none. The document's shard is found
//! and opened as `_explain` finds and opens it: no request crosses the
//! transport, and nothing is read beyond what opening the shard read.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{SearchError, ShardFailure};
use oss_reader::termvectors_api::{Doc, FieldAnswer, Found, Want, shard_term_vectors};
use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};
use serde_json::Value;

use crate::search::scope::ReadView;
use crate::search::scroll_request::read_body;
use crate::search::{Answer, SearchService, send};

#[path = "search_mtermvectors.rs"]
mod multi;

#[path = "search_term_filter.rs"]
mod filter;

/// The URL parameters the routes take.
const PARAMS: &[&str] = &[
    "fields",
    "fieldStatistics",
    "termStatistics",
    "field_statistics",
    "term_statistics",
    "offsets",
    "positions",
    "payloads",
    "routing",
    "realtime",
    "preference",
];

/// The most bytes of a request body, as `_mget`'s.
const MAX_BODY: usize = 1 << 20;

/// What the request asks for.
#[derive(Clone)]
struct Ask {
    filter: Option<filter::Filter>,
    fields: Option<Vec<String>>,
    want: Want,
    positions: bool,
    offsets: bool,
    /// An artificial document, shared by the items of a multi request.
    doc: Option<Arc<[u8]>>,
    routing: Option<String>,
}

/// The routes, by GET and POST, with an id and without one (an artificial
/// document in the body).
pub(in crate::search) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: &Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/{index}/_termvectors", "/{index}/_termvectors/{id}"] {
        for method in [Method::Get, Method::Post] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| match service
                    .term_vectors(req, resp)
                {
                    Ok(()) => Ok(()),
                    Err(Answer::Rest(e)) => Err(e),
                    Err(Answer::Search(e)) => send(resp, &e),
                },
            )?;
        }
    }
    multi::routes(router, service)
}

impl<S: BlobStore + 'static> SearchService<S> {
    fn term_vectors(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), Answer> {
        let started = Instant::now();
        let ask = ask(req).map_err(Answer::Rest)?;
        let id = req.path_param("id").map(|i| i.into_owned());
        if id.is_none() && ask.doc.is_none() {
            return Err(Answer::Rest(RestError::illegal_argument(
                "a term vectors request names a document by id or gives one as [doc]",
            )));
        }
        let targets = self.resolve_targets(req).map_err(Answer::Rest)?;
        if !matches!(targets, crate::search::multi::Targets::One) {
            return Err(Answer::Rest(RestError::illegal_argument(
                "a term vectors request names one index, and this names several or none",
            )));
        }
        let view = self.security_view_for(req, "indices:data/read/tv")?;
        let index = req.path_param("index").unwrap_or_default();
        let found = self.vectors_of(view.as_ref(), &index, id.as_deref(), &ask)?;
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut out = resp
            .start(200, Some(JSON), Length::Chunked, &[])
            .map_err(Answer::Rest)?;
        write_doc(
            &mut out,
            (&index, id.as_deref()),
            found.as_ref(),
            (&ask, took),
        )
        .map_err(|e| Answer::Rest(e.into()))?;
        out.flush().map_err(|e| Answer::Rest(e.into()))?;
        out.finish().map_err(Answer::Rest)
    }

    /// One document's vectors on its routed shard, under the caller's
    /// `view`: none when the document is not found.
    fn vectors_of(
        &self,
        view: Option<&ReadView>,
        index: &str,
        id: Option<&str>,
        ask: &Ask,
    ) -> Result<Option<Found>, Answer> {
        if view.is_some_and(|v| v.query.is_some())
            && (ask.want.field_statistics || ask.want.term_statistics || ask.doc.is_some())
        {
            return Err(Answer::Rest(RestError::exception(
                403,
                oss_rest::Exception::new(
                    "security_exception",
                    "term vectors with document-level security require a stored document, field_statistics=false and term_statistics=false",
                ),
            )));
        }
        if ask.filter.is_some()
            && (ask.doc.is_some()
                || !ask.want.term_statistics
                || !ask.want.field_statistics
                || ask.fields.is_none())
        {
            return Err(Answer::Rest(RestError::illegal_argument(
                "[filter] requires a stored document, fields, term_statistics and field_statistics",
            )));
        }
        let doc = match (id, &ask.doc) {
            (_, Some(doc)) => Doc::Given(doc),
            (Some(id), None) => Doc::Id(id),
            (None, None) => {
                return Err(Answer::Rest(RestError::illegal_argument(
                    "a term vectors request names a document by id or gives one as [doc]",
                )));
            }
        };
        if view
            .is_some_and(|v| !v.include.is_empty() || !v.hidden.is_empty() || !v.masked.is_empty())
        {
            return Err(Answer::Rest(RestError::exception(
                403,
                oss_rest::Exception::new(
                    "security_exception",
                    "term vectors are not served where field-level security hides or masks a field",
                ),
            )));
        }
        // What document-level security lets the caller see: a document it
        // hides is not found.
        let mut visible = SearchSource::default();
        crate::search::scope::narrow(&mut visible, view)?;
        let _admitted = self.slots.get().and_then(|slots| slots.admit(index));
        let (shard, (held, fresh)) = self.document_shard(index, id, ask.routing.as_deref())?;
        let open = fresh.as_deref().unwrap_or(&held.shard);
        shard_term_vectors(
            open,
            index,
            (doc, visible.query.as_ref()),
            ask.fields.as_deref(),
            ask.want,
            held.pinned.as_deref(),
        )
        .map_err(|e| {
            Answer::Search(Box::new(SearchError::on_shard(
                e.status,
                e.failure,
                ShardFailure {
                    // ALLOC: error path; the index name.
                    index: index.to_owned(),
                    shard,
                    // ALLOC: error path; the node id.
                    node: self.node_id.clone(),
                },
            )))
        })
    }
}

/// RestTermVectorsAction applies the URL options after the single body.
fn ask(req: &mut Request<'_>) -> Result<Ask, RestError> {
    let mut ask = defaults();
    let body = read_body(req, MAX_BODY, "a term vectors body is at most 1 MiB")?;
    if body.iter().all(u8::is_ascii_whitespace) {
        return ask_params(req, ask);
    }
    let Value::Object(keys) = serde_json::from_slice::<Value>(&body)
        .map_err(|e| RestError::illegal_argument(format!("the body is not JSON: {e}")))?
    else {
        return Err(RestError::illegal_argument("the body is not a JSON object"));
    };
    apply_keys(&mut ask, keys)?;
    ask_params(req, ask)
}

fn defaults() -> Ask {
    Ask {
        filter: None,
        fields: None,
        want: Want {
            field_statistics: true,
            term_statistics: false,
        },
        positions: true,
        offsets: true,
        doc: None,
        routing: None,
    }
}

/// RestTermVectorsAction.readURIParameters, also used for the multi template.
fn ask_params(req: &Request<'_>, mut ask: Ask) -> Result<Ask, RestError> {
    let flag = |name: &str, default: bool| match req.param(name) {
        None => Ok(default),
        Some(v) if !v.is_empty() && v.trim().is_empty() => Ok(default),
        Some(v) => crate::search::multi::parse_flag(Some(&v)),
    };
    ask.offsets = flag("offsets", ask.offsets)?;
    ask.positions = flag("positions", ask.positions)?;
    flag("payloads", true)?;
    flag("realtime", true)?;
    let terms = flag("termStatistics", ask.want.term_statistics)?;
    ask.want.term_statistics = flag("term_statistics", terms)?;
    let fields = flag("fieldStatistics", ask.want.field_statistics)?;
    ask.want.field_statistics = flag("field_statistics", fields)?;
    if let Some(routing) = req.param("routing") {
        ask.routing = Some(routing.into_owned());
    }
    if let Some(names) = req.param("fields") {
        // ALLOC: field names bounded by the parameter and the capped body.
        let selected = ask.fields.get_or_insert_with(Vec::new);
        selected.extend(
            names
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    Ok(ask)
}

/// A term vectors body's keys over what `ask` already holds.
fn apply_keys(ask: &mut Ask, keys: serde_json::Map<String, Value>) -> Result<(), RestError> {
    let boolean = |key: &str, v: &Value| {
        v.as_bool()
            .ok_or_else(|| RestError::illegal_argument(format!("[{key}] takes true or false")))
    };
    for (key, value) in keys {
        match key.as_str() {
            "doc" => {
                if !value.is_object() {
                    return Err(RestError::illegal_argument("[doc] is a JSON object"));
                }
                // ALLOC: the artificial document, bounded by the body.
                ask.doc = Some(Arc::from(value.to_string().into_bytes()));
            }
            "fields" => {
                let names = value
                    .as_array()
                    .ok_or_else(|| RestError::illegal_argument("[fields] is a list of names"))?;
                ask.fields = Some(
                    names
                        .iter()
                        .map(|n| n.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| {
                            RestError::illegal_argument("[fields] is a list of names")
                        })?,
                );
            }
            "field_statistics" => ask.want.field_statistics = boolean(&key, &value)?,
            "term_statistics" => ask.want.term_statistics = boolean(&key, &value)?,
            "positions" => ask.positions = boolean(&key, &value)?,
            "offsets" => ask.offsets = boolean(&key, &value)?,
            "payloads" => {
                boolean(&key, &value)?;
            }
            "routing" => {
                ask.routing = Some(
                    value
                        .as_str()
                        .ok_or_else(|| RestError::illegal_argument("[routing] is a string"))?
                        .to_owned(),
                );
            }
            "filter" => ask.filter = Some(filter::Filter::parse(&value)?),
            "per_field_analyzer" => {
                return Err(RestError::illegal_argument(format!(
                    "[{key}] is not supported by this node yet"
                )));
            }
            other => {
                return Err(RestError::illegal_argument(format!(
                    "unknown parameter [{other}] in a term vectors request"
                )));
            }
        }
    }
    Ok(())
}

/// Writes one document's answer as `TermVectorsResponse#toXContent` does.
fn write_doc(
    out: &mut dyn Write,
    (index, id): (&str, Option<&str>),
    found: Option<&Found>,
    (ask, took): (&Ask, u64),
) -> std::io::Result<()> {
    out.write_all(b"{\"_index\":")?;
    write_json_str(&mut *out, index)?;
    if let Some(id) = id {
        out.write_all(b",\"_id\":")?;
        write_json_str(&mut *out, id)?;
    }
    write!(
        out,
        ",\"_version\":{},\"found\":{},\"took\":{took}",
        found.map_or(0, |f| f.version),
        found.is_some()
    )?;
    if let Some(Found { fields, .. }) = found {
        out.write_all(b",\"term_vectors\":{")?;
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            write_field(&mut *out, field, ask)?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"}")
}

fn write_field(out: &mut dyn Write, field: &FieldAnswer, ask: &Ask) -> std::io::Result<()> {
    write_json_str(&mut *out, &field.vector.field)?;
    out.write_all(b":{")?;
    if let Some(stats) = &field.field {
        write!(
            out,
            "\"field_statistics\":{{\"sum_doc_freq\":{},\"doc_count\":{},\"sum_ttf\":{}}},",
            stats.sum_doc_freq, stats.doc_count, stats.sum_total_term_freq
        )?;
    }
    out.write_all(b"\"terms\":{")?;
    let selected = ask.filter.as_ref().map(|filter| filter.select(field));
    let mut first_term = true;
    for (i, term) in field.vector.terms.iter().enumerate() {
        let score = if let Some(terms) = &selected {
            let Some(score) = terms.score(i) else {
                continue;
            };
            Some(score)
        } else {
            None
        };
        if !first_term {
            out.write_all(b",")?;
        }
        first_term = false;
        write_json_str(&mut *out, &String::from_utf8_lossy(&term.term))?;
        out.write_all(b":{")?;
        if let Some(Some(stats)) = field.terms.get(i) {
            write!(
                out,
                "\"doc_freq\":{},\"ttf\":{},",
                stats.doc_freq, stats.total_term_freq
            )?;
        }
        write!(out, "\"term_freq\":{}", term.freq)?;
        let positions = ask.positions && !term.positions.is_empty();
        let offsets = ask.offsets && !term.offsets.is_empty();
        if positions || offsets {
            out.write_all(b",\"tokens\":[")?;
            let count = term.positions.len().max(term.offsets.len());
            for t in 0..count {
                if t > 0 {
                    out.write_all(b",")?;
                }
                out.write_all(b"{")?;
                let mut first = true;
                if positions && let Some(p) = term.positions.get(t) {
                    write!(out, "\"position\":{p}")?;
                    first = false;
                }
                if offsets && let Some((start, end)) = term.offsets.get(t) {
                    if !first {
                        out.write_all(b",")?;
                    }
                    write!(out, "\"start_offset\":{start},\"end_offset\":{end}")?;
                }
                out.write_all(b"}")?;
            }
            out.write_all(b"]")?;
        }
        if let Some(score) = score {
            write!(out, ",\"score\":{score:?}")?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"}}")
}
