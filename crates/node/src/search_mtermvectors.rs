//! `GET|POST /_mtermvectors` and `/{index}/_mtermvectors`: several
//! documents' term vectors in one request.
//!
//! Follows `RestMultiTermVectorsAction`, `MultiTermVectorsRequest#add` and
//! `MultiTermVectorsResponse#toXContent` (server/src/main/java/org/opensearch/)
//! at OpenSearch 3.10.0 ([mtermvectors](../../../docs/specs/mtermvectors/SPEC.md)).
//! Each item is answered as `_termvectors` answers one document, and written
//! before the next is computed; the items are capped.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};
use serde_json::{Map, Value};

use super::{Ask, MAX_BODY, apply_keys, ask_params, write_doc};
use crate::search::scroll_request::read_body;
use crate::search::{Answer, SearchService, send};

/// The URL parameters the routes take: `_termvectors`'s, and `ids`.
const PARAMS: &[&str] = &[
    "ids",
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

/// The most items one request names. Each item holds its options; an
/// artificial document in `parameters` is shared among them.
const MAX_ITEMS: usize = 100;

/// One document asked for.
struct Item {
    index: String,
    id: Option<String>,
    ask: Ask,
}

/// The routes, by GET and POST, with an index and without one.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: &Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_mtermvectors", "/{index}/_mtermvectors"] {
        for method in [Method::Get, Method::Post] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| match service
                    .multi_term_vectors(req, resp)
                {
                    Ok(()) => Ok(()),
                    Err(Answer::Rest(e)) => Err(e),
                    Err(Answer::Search(e)) => send(resp, &e),
                },
            )?;
        }
    }
    Ok(router)
}

impl<S: BlobStore + 'static> SearchService<S> {
    fn multi_term_vectors(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), Answer> {
        let path = req.path_param("index").map(|i| i.into_owned());
        let items = items(req, path.as_deref()).map_err(Answer::Rest)?;
        if path.is_some()
            && !matches!(
                self.resolve_targets(req).map_err(Answer::Rest)?,
                crate::search::multi::Targets::One
            )
        {
            return Err(Answer::Rest(RestError::illegal_argument(
                "a multi term vectors request names one index in its path, and this names several or none",
            )));
        }
        // With security on, the view is the path index's, and an item that
        // names another index is refused rather than read under it.
        let secured = self.scope.get().is_some();
        if secured && path.is_none() {
            return Err(Answer::Rest(RestError::exception(
                403,
                oss_rest::Exception::new(
                    "security_exception",
                    "under security, a multi term vectors request names its index in the path",
                ),
            )));
        }
        let view = self.security_view_for(req, "indices:data/read/mtv")?;
        let resolved = req.path_param("index");
        let mut out = resp
            .start(200, Some(JSON), Length::Chunked, &[])
            .map_err(Answer::Rest)?;
        let io = |e: std::io::Error| Answer::Rest(e.into());
        out.write_all(b"{\"docs\":[").map_err(io)?;
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.write_all(b",").map_err(io)?;
            }
            let started = Instant::now();
            let names_path = path.as_deref() == Some(item.index.as_str());
            let index = if names_path {
                resolved.as_deref().unwrap_or(&item.index)
            } else {
                &item.index
            };
            let got = if secured && !names_path {
                Err(Answer::Rest(RestError::exception(
                    403,
                    oss_rest::Exception::new(
                        "security_exception",
                        "under security, a multi term vectors item names its path's index",
                    ),
                )))
            } else if let Err((status, e)) = req.place_item(index) {
                Err(Answer::Rest(RestError::exception(status, e)))
            } else {
                self.vectors_of(view.as_ref(), index, item.id.as_deref(), &item.ask)
            };
            let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match got {
                Ok(found) => write_doc(
                    &mut out,
                    (index, item.id.as_deref()),
                    found.as_ref(),
                    (&item.ask, took),
                ),
                Err(e) => write_failure(&mut out, index, item.id.as_deref(), &e),
            }
            .map_err(io)?;
        }
        out.write_all(b"]}").map_err(io)?;
        out.flush().map_err(io)?;
        out.finish().map_err(Answer::Rest)
    }
}

/// The items a request names: its `docs`, then its `ids`, each from the
/// URL's options and the body's `parameters`, as `MultiTermVectorsRequest#add`
/// reads them.
fn items(req: &mut Request<'_>, path: Option<&str>) -> Result<Vec<Item>, RestError> {
    let mut template = ask_params(req, super::defaults())?;
    let mut ids: Vec<String> = req
        .param("ids")
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                // ALLOC: the ids in one parameter, bounded by its length.
                .collect()
        })
        .unwrap_or_default();
    let body = read_body(req, MAX_BODY, "a multi term vectors body is at most 1 MiB")?;
    // ALLOC: the body's items, bounded by the body.
    let mut docs: Vec<Map<String, Value>> = Vec::new();
    if !body.iter().all(u8::is_ascii_whitespace) {
        let Value::Object(keys) = serde_json::from_slice::<Value>(&body)
            .map_err(|e| RestError::illegal_argument(format!("the body is not JSON: {e}")))?
        else {
            return Err(RestError::illegal_argument("the body is not a JSON object"));
        };
        for (key, value) in keys {
            match (key.as_str(), value) {
                ("docs", Value::Array(list)) => {
                    for doc in list {
                        let Value::Object(doc) = doc else {
                            return Err(RestError::illegal_argument(
                                "docs array element should include an object",
                            ));
                        };
                        docs.push(doc);
                    }
                }
                ("ids", Value::Array(list)) => {
                    for id in list {
                        ids.push(match id {
                            Value::String(s) => s,
                            Value::Number(n) => n.to_string(),
                            _ => {
                                return Err(RestError::illegal_argument(
                                    "ids array element should only contain ids",
                                ));
                            }
                        });
                    }
                }
                ("parameters", Value::Object(keys)) => apply_keys(&mut template, keys)?,
                (other, _) => {
                    return Err(RestError::illegal_argument(format!(
                        "_mtermvectors: Parameter [{other}] not supported"
                    )));
                }
            }
        }
    }
    let count = docs.len().saturating_add(ids.len());
    if count == 0 {
        return Err(RestError::illegal_argument(
            "a multi term vectors request names at least one document",
        ));
    }
    if count > MAX_ITEMS {
        return Err(RestError::illegal_argument(format!(
            "a multi term vectors request names at most {MAX_ITEMS} documents, and this names {count}"
        )));
    }
    let index_of = |named: Option<String>| {
        named
            .or_else(|| path.map(str::to_owned))
            .ok_or_else(|| RestError::illegal_argument("a multi term vectors item names no index"))
    };
    // ALLOC: one item a document asked for, at most MAX_ITEMS.
    let mut items = Vec::with_capacity(count);
    for mut doc in docs {
        let index = match doc.remove("_index") {
            None => None,
            Some(Value::String(s)) => Some(s),
            Some(_) => return Err(RestError::illegal_argument("[_index] is a string")),
        };
        let id = match doc.remove("_id") {
            None => None,
            Some(Value::String(s)) => Some(s),
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(_) => return Err(RestError::illegal_argument("[_id] is a string")),
        };
        if id.is_some() && doc.contains_key("doc") {
            return Err(RestError::illegal_argument(
                "either [id] or [doc] can be specified, but not both!",
            ));
        }
        // The template's artificial document is shared, never copied.
        let mut ask = template.clone();
        apply_keys(&mut ask, doc)?;
        if id.is_none() && ask.doc.is_none() {
            return Err(RestError::illegal_argument(
                "a multi term vectors item names a document by id or gives one as [doc]",
            ));
        }
        items.push(Item {
            index: index_of(index)?,
            id,
            ask,
        });
    }
    for id in ids {
        items.push(Item {
            index: index_of(None)?,
            id: Some(id),
            ask: template.clone(),
        });
    }
    Ok(items)
}

/// A failed item: its index, its id and the `error` object its error's body
/// holds, as `MultiTermVectorsResponse` draws a failure.
fn write_failure(
    out: &mut dyn Write,
    index: &str,
    id: Option<&str>,
    e: &Answer,
) -> std::io::Result<()> {
    // ALLOC: error path; the error's body.
    let mut body = Vec::new();
    match e {
        Answer::Rest(e) => e.write_body(&mut body)?,
        Answer::Search(e) => body = e.to_body(),
    }
    let error = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|mut v| v.get_mut("error").map(Value::take));
    out.write_all(b"{\"_index\":")?;
    write_json_str(&mut *out, index)?;
    out.write_all(b",\"_id\":")?;
    match id {
        Some(id) => write_json_str(&mut *out, id)?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b",\"error\":")?;
    match error {
        Some(error @ Value::Object(_)) => write!(out, "{error}")?,
        other => {
            out.write_all(b"{\"type\":\"exception\",\"reason\":")?;
            write_json_str(
                &mut *out,
                other.as_ref().and_then(Value::as_str).unwrap_or_default(),
            )?;
            out.write_all(b"}")?;
        }
    }
    out.write_all(b"}")
}
