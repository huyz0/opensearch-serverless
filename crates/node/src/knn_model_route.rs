//! `/_plugins/_knn/models`: the k-NN plugin's model store, served natively
//! over a document set (docs/specs/knn-plugin-api, ADR 0086).
//!
//! A model is one document of the `knn/models/` set, kept as the plugin's
//! own `_source` (`model_id`, `model_blob`, `state`, `timestamp`,
//! `description`, `error`, `space_type`, `dimension`, `engine`). A read is
//! the marker's read and the content's; nothing lists: a search reads the
//! marker's names and the page of documents it returns. Shapes follow the
//! plugin's documentation and are provisional until a stock recording
//! exists.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::DocKind;
use oss_meta::{DescriptorStore, DocSet, MetaError};

use crate::knn_model_refs::ModelRefs;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Value, json};

use crate::route_util::{read_body, refuse};

/// The plugin's model index, shown as every hit's `_index`.
const INDEX: &str = ".opensearch-knn-models";
/// The most hits a search page returns.
const MAX_PAGE: usize = 100;
/// The query parameters a model request accepts.
const PARAMS: &[&str] = &[
    "from",
    "size",
    "master_timeout",
    "timeout",
    "filter_path",
    "_source_excludes",
];

fn bad(reason: impl Into<String>) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

fn not_found(id: &str) -> RestError {
    refuse(
        404,
        "resource_not_found_exception",
        // ALLOC: error path; one message.
        format!("Model \"{id}\" does not exist"),
    )
}

fn failed(e: &MetaError) -> RestError {
    match e {
        MetaError::InvalidDocName(_) | MetaError::InvalidArgument(_) => bad(e.to_string()),
        // ALLOC: error path; one message.
        other => refuse(500, "knn_model_store_failure", other.to_string()),
    }
}

/// Serves the model routes over one deployment's object store.
pub struct KnnModelService {
    store: Arc<dyn BlobStore>,
    base: String,
    buffer_bytes: usize,
    refs: Option<(Arc<ModelRefs>, DescriptorStore)>,
}

impl KnnModelService {
    /// A service over the models under `base` in `store`; a request holds up
    /// to `buffer_bytes` for a marker.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str, buffer_bytes: usize) -> Self {
        Self {
            store: Arc::clone(store),
            // ALLOC: one copy of the base, once.
            base: base.to_owned(),
            buffer_bytes,
            refs: None,
        }
    }

    /// Refuses a delete of a model an index in `descriptors` still names,
    /// as `refs` records.
    #[must_use]
    pub fn with_refs(mut self, refs: Arc<ModelRefs>, descriptors: DescriptorStore) -> Self {
        self.refs = Some((refs, descriptors));
        self
    }

    /// The indices that still exist among those naming `id`, after the
    /// references to ones that do not are pruned; empty when nothing
    /// names it. When the model is free it stays marked as being deleted, until
    /// the delete ends.
    fn users(&self, id: &str) -> Result<Vec<String>, RestError> {
        let Some((refs, descriptors)) = &self.refs else {
            return Ok(Vec::new());
        };
        let mut live = Vec::new();
        for name in refs.begin_delete(id)? {
            // ALLOC: one record buffer an index named, buffer_bytes.
            let mut buf = vec![0u8; self.buffer_bytes];
            match descriptors.get(&name, &mut buf) {
                // A reference stays only while the index still maps the model:
                // a deleted index, or one made again under the name without
                // it, left the reference stale.
                Ok(Some(record))
                    if record.mapping.as_deref().is_some_and(|m| {
                        crate::knn_model_refs::model_ids(m).iter().any(|n| n == id)
                    }) =>
                {
                    live.push(name);
                }
                Ok(_) => refs.remove(id, &name),
                Err(e) => {
                    refs.end_delete(id);
                    return Err(refuse(500, "knn_model_store_failure", e.to_string()));
                }
            }
        }
        if !live.is_empty() {
            refs.end_delete(id);
        }
        Ok(live)
    }

    fn set(&self) -> Result<DocSet, RestError> {
        DocSet::new(Arc::clone(&self.store), &self.base, DocKind::KnnModels).map_err(|e| failed(&e))
    }

    fn marker(&self, req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
        Ok(vec![0u8; self.buffer_bytes])
    }

    fn doc_buffer(req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        let bytes = DocKind::KnnModels.max_doc_bytes();
        req.body().reserve(bytes)?;
        // ALLOC: one document buffer a request, the kind's bound, reserved above.
        Ok(vec![0u8; bytes])
    }

    fn id_of(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a model id is required"))
    }

    fn stored(
        &self,
        id: &str,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Option<Value>, RestError> {
        match self.set()?.get(id, marker, doc) {
            Ok(Some(n)) => serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default())
                .map(|mut model| {
                    crate::knn_model_doc::read_stale_as_failed(
                        &mut model,
                        crate::clock::now_millis(),
                    );
                    Some(model)
                })
                .map_err(|_| {
                    refuse(
                        500,
                        "knn_model_store_failure",
                        "a stored model is unreadable",
                    )
                }),
            Ok(None) => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }

    /// Whether a model named `id` is stored: the marker's read.
    pub(crate) fn exists(&self, id: &str) -> Result<bool, RestError> {
        let mut marker = vec![0u8; self.buffer_bytes];
        let names = self.set()?.names(&mut marker).map_err(|e| failed(&e))?;
        Ok(names.iter().any(|n| n == id))
    }

    /// Stores `doc` as model `id`; with `require_absent` an existing model
    /// is refused.
    pub(crate) fn put(&self, id: &str, doc: &[u8], require_absent: bool) -> Result<(), RestError> {
        // ALLOC: one marker buffer a write, buffer_bytes.
        let mut marker = vec![0u8; self.buffer_bytes];
        match self.set()?.put(id, doc, require_absent, &mut marker) {
            Ok(()) => Ok(()),
            Err(MetaError::AlreadyExists) => Err(refuse(
                400,
                "action_request_validation_exception",
                // ALLOC: error path; one message.
                format!("Validation Failed: 1: Model with id=\"{id}\" already exists;"),
            )),
            Err(e) => Err(failed(&e)),
        }
    }

    /// `GET /_plugins/_knn/models/{id}`.
    fn get(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = Self::id_of(req)?;
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let model = self
            .stored(&id, &mut marker, &mut doc)?
            .ok_or_else(|| not_found(&id))?;
        resp.send(200, JSON, model.to_string().as_bytes())
    }

    /// `DELETE /_plugins/_knn/models/{id}`: refused while the model trains.
    fn delete(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = Self::id_of(req)?;
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let model = self
            .stored(&id, &mut marker, &mut doc)?
            .ok_or_else(|| not_found(&id))?;
        if model["state"] == "training" {
            return Err(bad(format!(
                "Cannot delete model \"{id}\". Model is still in training"
            )));
        }
        let users = self.users(&id)?;
        if !users.is_empty() {
            return Err(refuse(
                409,
                "delete_model_exception",
                // ALLOC: error path; one message.
                format!(
                    "Cannot delete model [{id}].  Model is in use by the following indices [{}], which must be deleted first.",
                    users.join(", ")
                ),
            ));
        }
        let deleted = self.set()?.delete(&id, &mut marker);
        if let Some((refs, _)) = &self.refs {
            refs.end_delete(&id);
        }
        if !deleted.map_err(|e| failed(&e))? {
            return Err(not_found(&id));
        }
        let body = json!({"model_id": id, "result": "deleted"});
        resp.send(200, JSON, body.to_string().as_bytes())
    }

    /// `GET|POST /_plugins/_knn/models/_search`: a page of models in id
    /// order (or reverse id order), chosen by `match_all`, `ids` or a `term`
    /// on `state`. `model_blob` is left out of every hit; a `term` reads
    /// every model of the set, at most the set's bound.
    fn search(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let raw = read_body(
            req,
            DocKind::KnnModels.max_doc_bytes(),
            "the body is over the limit for a search",
        )?;
        let body: Value = if raw.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&raw).map_err(|e| bad(format!("invalid body: {e}")))?
        };
        let number = |name: &str, default: usize| -> Result<usize, RestError> {
            match body.get(name).filter(|v| !v.is_null()) {
                Some(v) => v
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| bad(format!("[{name}] must be a whole number"))),
                None => req.param(name).map_or(Ok(default), |v| {
                    v.parse::<usize>()
                        .map_err(|_| bad(format!("[{name}] must be a number")))
                }),
            }
        };
        let (from, size) = (number("from", 0)?, number("size", 10)?.min(MAX_PAGE));
        let query = Query::of(body.get("query"))?;
        let sort = sort_of(body.get("sort"))?;
        let excludes = source_excludes(
            req.param("_source_excludes").as_deref(),
            body.get("_source"),
        );
        let mut marker = self.marker(req)?;
        let mut names = self.set()?.names(&mut marker).map_err(|e| failed(&e))?;
        if let Query::Ids(ids) = &query {
            names.retain(|n| ids.contains(n));
        }
        if sort == Some(Order::Desc) {
            names.reverse();
        }
        let mut doc = Self::doc_buffer(req)?;
        let mut total = names.len();
        // ALLOC: one entry per hit, at most the page size, 100.
        let mut hits = Vec::new();
        let mut matched = 0usize;
        // Only a term reads models it does not show; the others read the page.
        let skipped = if matches!(query, Query::State(_)) {
            0
        } else {
            from
        };
        for name in names.iter().skip(skipped) {
            let seen = matched.saturating_add(skipped);
            let wanted_page = seen >= from && hits.len() < size;
            if !wanted_page && !matches!(query, Query::State(_)) {
                break;
            }
            let Some(model) = self.stored(name, &mut marker, &mut doc)? else {
                continue;
            };
            if let Query::State(state) = &query
                && model["state"] != state.as_str()
            {
                continue;
            }
            matched = matched.saturating_add(1);
            if wanted_page {
                hits.push(hit(name, model, sort.is_some(), &excludes));
            }
        }
        if matches!(query, Query::State(_)) {
            total = matched;
        }
        let out = json!({
            "took": 0, "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {"total": {"value": total, "relation": "eq"},
                     "max_score": if sort.is_some() { Value::Null } else { json!(1.0) },
                     "hits": hits},
        });
        resp.send(200, JSON, out.to_string().as_bytes())
    }
}

/// One hit: the model without its blob, as the plugin's search shows a
/// stored model (`model_definition` as text, `data_type` upper case).
fn hit(id: &str, mut model: Value, sorted: bool, excludes: &Excludes) -> Value {
    if let Some(fields) = model.as_object_mut() {
        fields.remove("model_blob");
        if let Some(def) = fields.get("model_definition").filter(|d| d.is_object()) {
            let text = def.to_string();
            fields.insert("model_definition".into(), Value::from(text));
        }
        if let Some(Value::String(t)) = fields.get_mut("data_type") {
            *t = t.to_uppercase();
        }
    }
    if let Some(fields) = model.as_object_mut() {
        for name in &excludes.names {
            fields.remove(name);
        }
    }
    let mut out = json!({"_index": INDEX, "_id": id, "_score": if sorted { Value::Null } else { json!(1.0) }, "_source": model});
    if excludes.no_source {
        out.as_object_mut().map(|o| o.remove("_source"));
    }
    if sorted {
        out["sort"] = json!([id]);
    }
    out
}

/// The fields a search leaves out of each hit besides `model_blob`.
struct Excludes {
    names: Vec<String>,
    no_source: bool,
}

/// Reads `_source_excludes` and the body's `_source` (`false`, a field, a
/// list of them, or `{"excludes": ...}`).
fn source_excludes(param: Option<&str>, body: Option<&Value>) -> Excludes {
    // ALLOC: the names a request excludes, bounded by the request.
    let mut names: Vec<String> = param
        .map(|p| p.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let mut no_source = false;
    let listed = |v: &Value, into: &mut Vec<String>| match v {
        Value::String(s) => into.push(s.clone()),
        Value::Array(a) => into.extend(a.iter().filter_map(|x| x.as_str().map(str::to_owned))),
        _ => {}
    };
    match body {
        Some(Value::Bool(false)) => no_source = true,
        Some(Value::Object(o)) => {
            if let Some(e) = o.get("excludes").or_else(|| o.get("exclude")) {
                listed(e, &mut names);
            }
        }
        _ => {}
    }
    Excludes { names, no_source }
}

/// What a model search selects.
enum Query {
    All,
    Ids(Vec<String>),
    State(String),
}

impl Query {
    fn of(query: Option<&Value>) -> Result<Self, RestError> {
        let Some(query) = query else {
            return Ok(Self::All);
        };
        let one = query
            .as_object()
            .filter(|m| m.len() == 1)
            .ok_or_else(|| bad("a query must be one object with one query type"))?;
        match one.iter().next() {
            Some((kind, _)) if kind == "match_all" => Ok(Self::All),
            Some((kind, body)) if kind == "ids" => Ok(Self::Ids(
                body.get("values")
                    .and_then(Value::as_array)
                    .map(|v| {
                        v.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            )),
            Some((kind, body)) if kind == "term" => {
                let state = body.get("state").and_then(|s| {
                    s.as_str()
                        .or_else(|| s.get("value").and_then(Value::as_str))
                });
                state
                    .map(|s| Self::State(s.to_owned()))
                    .ok_or_else(|| bad("only a term on [state] is served"))
            }
            Some((kind, _)) => Err(bad(format!(
                "query [{kind}] is not served: it would read every model, so only match_all, ids and a term on state are"
            ))),
            None => Err(bad("empty query")),
        }
    }
}

/// The order a search sorts in: ascending or descending model id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    Asc,
    Desc,
}

/// The one sort a search may name: `model_id`, either way.
fn sort_of(sort: Option<&Value>) -> Result<Option<Order>, RestError> {
    let Some(sort) = sort.filter(|s| !s.is_null()) else {
        return Ok(None);
    };
    let first = match sort {
        Value::Array(items) if items.len() == 1 => &items[0],
        Value::Array(_) => return Err(bad("a search sorts by [model_id] alone")),
        one => one,
    };
    let order = match first {
        Value::String(field) if field == "model_id" => "asc",
        Value::Object(m) if m.len() == 1 => match m.get("model_id") {
            Some(Value::String(o)) => o,
            Some(Value::Object(o)) => o.get("order").and_then(Value::as_str).unwrap_or("asc"),
            _ => return Err(bad("a search sorts by [model_id] alone")),
        },
        _ => return Err(bad("a search sorts by [model_id] alone")),
    };
    match order {
        "asc" => Ok(Some(Order::Asc)),
        "desc" => Ok(Some(Order::Desc)),
        other => Err(bad(format!("sort order [{other}] is not asc or desc"))),
    }
}

type Handler = fn(&KnnModelService, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>;

/// The model routes.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<KnnModelService>) -> Result<Router, RouteError> {
    let table: [(Method, &'static str, Handler); 4] = [
        (
            Method::Get,
            "/_plugins/_knn/models/{id}",
            KnnModelService::get,
        ),
        (
            Method::Delete,
            "/_plugins/_knn/models/{id}",
            KnnModelService::delete,
        ),
        (
            Method::Get,
            "/_plugins/_knn/models/_search",
            KnnModelService::search,
        ),
        (
            Method::Post,
            "/_plugins/_knn/models/_search",
            KnnModelService::search,
        ),
    ];
    let mut router = router;
    for (method, path, handler) in table {
        let service = Arc::clone(service);
        router = router.route(
            method,
            path,
            PARAMS,
            move |q: &mut Request<'_>, r: &mut Response<'_>| handler(&service, q, r),
        )?;
    }
    Ok(router)
}
