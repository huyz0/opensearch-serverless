//! `GET|POST [/{index}]/_mget`: many document gets in one request.
//!
//! Follows `RestMultiGetAction` and `MultiGetRequest#add`
//! (server/src/main/java/org/opensearch/action/get/) at huyz0/OpenSearch@49f238ed:
//! a `docs` array of `_index`, `_id`, `routing` and `_source`, or an `ids`
//! array under a default index, each answered as the document get answers
//! it, a failure in its place. Each document is one get of its shard's
//! owner, as a get of it alone would be, so the request costs what its
//! gets cost and nothing more.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;

use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};
use oss_writer::bulk::IndexInfo;
use serde_json::Value;

use crate::bulk_route::refresh;
use crate::get_route::{GetService, SourceAsk, VersionAsk, source_params, write_doc};
use crate::route_util::read_body;

/// What a multi get takes.
const PARAMS: &[&str] = &[
    "realtime",
    "refresh",
    "routing",
    "preference",
    "_source",
    "_source_includes",
    "_source_excludes",
];

/// The largest body read.
const MAX_BODY: usize = 1 << 20;

/// The most documents one request gets.
const MAX_DOCS: usize = 10_000;

/// One document asked for.
#[derive(Debug, PartialEq)]
struct Item {
    index: String,
    id: String,
    routing: Option<String>,
    /// The item's own `_source`: fetch, includes, excludes.
    source: Option<(bool, Vec<String>, Vec<String>)>,
    /// The item's `version`: a found document of another one is this item's
    /// `version_conflict_engine_exception`.
    version: Option<i64>,
}

/// An item's `version` and `version_type`, read as `MultiGetRequest.Item.parse`
/// does: a number or a numeric string, and a type that must be one of the three.
fn item_version(d: &Value) -> Result<Option<i64>, RestError> {
    if let Some(kind) = d.get("version_type") {
        let named = kind
            .as_str()
            .and_then(oss_writer::index::VersionType::parse);
        if named.is_none() {
            return Err(RestError::illegal_argument(format!(
                // ALLOC: error path; one message.
                "No version type match [{}]",
                kind.as_str()
                    .map_or_else(|| kind.to_string(), str::to_owned)
            )));
        }
    }
    match d.get("version") {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_str().and_then(|t| t.parse().ok()))
            .map(Some)
            .ok_or_else(|| {
                // ALLOC: error path; one message.
                RestError::illegal_argument(format!(
                    "Failed to parse long value [{v}] of [version]"
                ))
            }),
    }
}

fn validation(reason: &str) -> RestError {
    RestError::exception(
        400,
        // ALLOC: error path; one message.
        oss_rest::Exception::new(
            "action_request_validation_exception",
            format!("Validation Failed: 1: {reason};"),
        ),
    )
}

/// The strings of a `_source` value given as a string or an array.
fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            // ALLOC: the names in one item, bounded by the body.
            .collect(),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            // ALLOC: the names in one item, bounded by the body.
            .collect(),
        _ => Vec::new(),
    }
}

/// An item's `_source`, as `FetchSourceContext.fromXContent` reads it.
fn item_source(v: &Value) -> Result<(bool, Vec<String>, Vec<String>), RestError> {
    match v {
        Value::Bool(b) => Ok((*b, Vec::new(), Vec::new())),
        Value::String(_) | Value::Array(_) => Ok((true, strings(v), Vec::new())),
        Value::Object(o) => {
            let pick = |a: &str, b: &str| {
                o.get(a)
                    .or_else(|| o.get(b))
                    .map(strings)
                    .unwrap_or_default()
            };
            Ok((
                true,
                pick("includes", "include"),
                pick("excludes", "exclude"),
            ))
        }
        _ => Err(RestError::illegal_argument(
            "Expected one of [TRUE, FALSE, VALUE_STRING, START_ARRAY, START_OBJECT] for _source",
        )),
    }
}

/// The documents `body` asks for, `default` naming the index of any that
/// does not name one.
fn items(
    body: &[u8],
    default: Option<&str>,
    map: Option<&dyn oss_rest::IndexMap>,
) -> Result<Vec<Item>, RestError> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| RestError::json_parse(e.to_string()))?;
    // ALLOC: one item a document asked for, at most MAX_DOCS.
    let mut out = Vec::new();
    let text = |d: &Value, k: &str| d.get(k).and_then(Value::as_str).map(str::to_owned);
    if let Some(docs) = v.get("docs").and_then(Value::as_array) {
        for (i, d) in docs.iter().enumerate() {
            let named = match (text(d, "_index"), map) {
                (Some(name), Some(map)) => Some(map.map(&name)?.into_owned()),
                (named, _) => named,
            };
            let index = named.or_else(|| default.map(str::to_owned));
            let Some(index) = index else {
                return Err(validation(&format!("index is missing for doc {i}")));
            };
            let Some(id) = text(d, "_id") else {
                return Err(validation(&format!("id is missing for doc {i}")));
            };
            let routing = text(d, "routing").or_else(|| text(d, "_routing"));
            let source = d.get("_source").map(item_source).transpose()?;
            out.push(Item {
                index,
                id,
                routing,
                source,
                version: item_version(d)?,
            });
        }
    } else if let Some(ids) = v.get("ids").and_then(Value::as_array) {
        let Some(index) = default else {
            return Err(validation("index is missing for doc 0"));
        };
        for (i, id) in ids.iter().enumerate() {
            let Some(id) = id.as_str() else {
                return Err(validation(&format!("id is missing for doc {i}")));
            };
            out.push(Item {
                // ALLOC: one name and id a document.
                index: index.to_owned(),
                id: id.to_owned(),
                routing: None,
                source: None,
                version: None,
            });
        }
    }
    if out.is_empty() {
        return Err(validation("no documents to get"));
    }
    if out.len() > MAX_DOCS {
        return Err(RestError::illegal_argument(
            "a multi get asks for at most 10,000 documents",
        ));
    }
    Ok(out)
}

fn handle(
    service: &GetService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let default = req.path_param("index").map(|i| i.into_owned());
    let realtime = !matches!(req.param("realtime").as_deref(), Some("false"));
    let refresh = refresh(req.param("refresh").as_deref())?;
    let routing = req.param("routing").map(|r| r.into_owned());
    let (fetch, includes, excludes) = source_params(req);
    SourceAsk::new(fetch, &includes, &excludes)?;
    let body = read_body(req, MAX_BODY, "a multi get body is at most 1 MiB")?;
    let map = req.index_map();
    let items = items(&body, default.as_deref(), map.as_deref())?;
    let slots = items
        .len()
        .checked_mul(2)
        .ok_or_else(|| RestError::simple(500, "multi get scratch size overflow"))?;
    let scratch = slots
        .checked_mul(std::mem::size_of::<&str>())
        .ok_or_else(|| RestError::simple(500, "multi get scratch size overflow"))?;
    req.body().reserve(scratch)?;
    // ALLOC: at most MAX_DOCS requested names and MAX_DOCS resolved targets,
    // borrowing their text; the complete vector capacity is reserved above.
    let mut names = Vec::with_capacity(slots);
    names.extend(items.iter().map(|item| item.index.as_str()));
    names.sort_unstable();
    names.dedup();
    service.authorize_mget(req, &names)?;
    // ALLOC: one entry a shard refreshed, bounded by the items.
    let mut refreshed = HashSet::new();
    // ALLOC: one entry a distinct index name the items give, bounded by the items.
    let mut resolved: HashMap<&str, Result<IndexInfo, RestError>> = HashMap::new();
    // The names placed in another serverless cluster: their refusal names
    // only what the client sent, so it needs no authorization of its own.
    // ALLOC: one entry a refused name, bounded by the items.
    let mut elsewhere: HashSet<&str> = HashSet::new();
    for name in &names {
        let found = match req.place_item(name) {
            Ok(()) => service.resolve(name),
            Err((status, e)) => {
                elsewhere.insert(*name);
                Err(RestError::exception(status, e))
            }
        };
        resolved.insert(*name, found);
    }
    if resolved.iter().any(|(name, index)| {
        !elsewhere.contains(name)
            && index
                .as_ref()
                .is_err_and(|error| error.status() != 404 && error.status() != 503)
    }) {
        // Resolution errors can contain ungranted alias member names. The
        // 404 from GetService::resolve, and its 503 for a store that did not
        // answer, name only the caller's requested name.
        service.authorize_mget_resolution_error(req)?;
    }
    names.extend(
        resolved
            .values()
            .filter_map(|index| index.as_ref().ok().map(|index| index.name.as_str())),
    );
    names.sort_unstable();
    names.dedup();
    // One held policy must allow every requested and concrete name together.
    // No fetch or refresh precedes this check, even for the first good item.
    service.authorize_mget(req, &names)?;
    let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
    out.write_all(b"{\"docs\":[")?;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        let routing = item.routing.as_deref().or(routing.as_deref());
        let source = match &item.source {
            Some((f, inc, exc)) => SourceAsk::new(*f, inc, exc),
            None => SourceAsk::new(fetch, &includes, &excludes),
        };
        let index = resolved
            .get(item.index.as_str())
            .cloned()
            .unwrap_or_else(|| Err(RestError::simple(500, "multi get index was not resolved")));
        let got = source.and_then(|s| {
            service
                .fetch_refreshing(
                    index?,
                    &item.id,
                    routing,
                    realtime,
                    refresh.then_some(&mut refreshed),
                )
                .map(|(index, found)| (index, found, s))
                .and_then(|(index, found, s)| {
                    if let Some(version) = item.version {
                        VersionAsk::of(version).check(&index, &item.id, routing, found.as_ref())?;
                    }
                    Ok((index, found, s))
                })
        });
        match got {
            Ok((index, found, source)) => {
                write_doc(&mut out, &index.name, &item.id, found.as_ref(), source)?
            }
            Err(e) => {
                out.write_all(b"{\"_index\":")?;
                write_json_str(&mut out, &item.index)?;
                out.write_all(b",\"_id\":")?;
                write_json_str(&mut out, &item.id)?;
                out.write_all(b",\"error\":")?;
                write_error(&mut out, &e)?;
                out.write_all(b"}")?;
            }
        }
    }
    out.write_all(b"]}")?;
    out.flush()?;
    out.finish()
}

/// The `error` object of a failed item: what the error's body holds under
/// `error`, or its message.
fn write_error(out: &mut dyn Write, e: &RestError) -> std::io::Result<()> {
    match e.as_exception() {
        Some(ex) => {
            out.write_all(b"{\"root_cause\":[{")?;
            ex.root().write_members(out, false)?;
            out.write_all(b"}],")?;
            ex.write_members(out, true)?;
            out.write_all(b"}")
        }
        None => {
            // ALLOC: error path; the error's body.
            let mut body = Vec::new();
            e.write_body(&mut body)?;
            let message = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default();
            out.write_all(b"{\"type\":\"exception\",\"reason\":")?;
            write_json_str(&mut *out, &message)?;
            out.write_all(b"}")
        }
    }
}

/// Registers `GET|POST /_mget` and `GET|POST /{index}/_mget`.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn routes(router: Router, service: &Arc<GetService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_mget", "/{index}/_mget"] {
        for method in [Method::Get, Method::Post] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| handle(&service, req, resp),
            )?;
        }
    }
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_and_ids_are_read_as_stock_reads_them() {
        let docs = items(
            br#"{"docs":[{"_index":"a","_id":"1","routing":"r","_source":["x"]},{"_id":"2","_source":{"excludes":"y"}}]}"#,
            Some("d"),
            None,
        )
        .expect("docs");
        assert_eq!(docs[0].routing.as_deref(), Some("r"));
        assert_eq!(docs[0].source, Some((true, vec!["x".to_owned()], vec![])));
        assert_eq!(docs[1].index, "d");
        assert_eq!(docs[1].source, Some((true, vec![], vec!["y".to_owned()])));
        let ids = items(br#"{"ids":["1","2"]}"#, Some("d"), None).expect("ids");
        assert_eq!((ids.len(), ids[1].id.as_str()), (2, "2"));
        assert_eq!(
            items(
                br#"{"docs":[{"_id":"1","_source":false}]}"#,
                Some("d"),
                None
            )
            .expect("ok")[0]
                .source,
            Some((false, vec![], vec![]))
        );
    }

    #[test]
    fn a_body_that_names_nothing_or_misses_a_name_is_refused() {
        for (body, default) in [
            (&br#"{}"#[..], Some("d")),
            (br#"{"docs":[]}"#, Some("d")),
            (br#"{"docs":[{"_id":"1"}]}"#, None),
            (br#"{"docs":[{"_index":"a"}]}"#, None),
            (br#"{"ids":["1"]}"#, None),
            (br#"{"ids":[1]}"#, Some("d")),
            (br#"{"docs":[{"_index":"a","_id":"1","_source":1}]}"#, None),
            (br#"not json"#, None),
        ] {
            assert!(
                items(body, default, None).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        let many = format!(r#"{{"ids":[{}]}}"#, vec!["\"x\""; MAX_DOCS + 1].join(","));
        assert!(items(many.as_bytes(), Some("d"), None).is_err());
    }
}
