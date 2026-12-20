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
use knn_model_query::{Order, Query, hit, sort_of, source_excludes};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Value, json};

use crate::route_util::{read_body, refuse};

#[path = "knn_model_query.rs"]
mod knn_model_query;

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

/// Called with the id of a model once it is deleted.
pub type DeleteHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Serves the model routes over one deployment's object store.
pub struct KnnModelService {
    store: Arc<dyn BlobStore>,
    base: String,
    buffer_bytes: usize,
    refs: Option<(Arc<ModelRefs>, DescriptorStore)>,
    /// Told the id of each model this service deletes.
    on_delete: Option<DeleteHook>,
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
            on_delete: None,
        }
    }

    /// Calls `hook` with the id of each model deleted, once it is gone: the
    /// node closes the model it holds resident.
    #[must_use]
    pub fn with_delete_hook(mut self, hook: DeleteHook) -> Self {
        self.on_delete = Some(hook);
        self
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

    /// What a request holds for a marker.
    pub(crate) fn buffer_bytes(&self) -> usize {
        self.buffer_bytes
    }

    /// The key of the object holding model `id`'s blob written by `run`.
    fn blob_key(&self, id: &str, run: &str) -> String {
        // ALLOC: one key, the length of its parts.
        [
            self.base.as_str(),
            DocKind::KnnModels.dir(),
            "blobs/",
            id,
            "/",
            run,
        ]
        .concat()
    }

    /// Writes `bytes` as the object of model `id`'s `run`.
    pub(crate) fn put_blob(&self, id: &str, run: &str, bytes: &[u8]) -> Result<(), RestError> {
        // ALLOC: one transfer buffer a write, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        self.store
            .put(
                &self.blob_key(id, run),
                &mut oss_blob::SliceSource::new(bytes),
                &mut buf,
            )
            .map_err(|e| refuse(500, "knn_model_store_failure", e.to_string()))
    }

    /// Reads the object of model `id`'s `run`, which is `len` bytes.
    pub(crate) fn get_blob(&self, id: &str, run: &str, len: usize) -> Result<Vec<u8>, RestError> {
        // ALLOC: the blob, len bytes, reserved by the caller.
        let mut out = Vec::with_capacity(len);
        // ALLOC: one transfer buffer a read, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        self.store
            .get(
                &self.blob_key(id, run),
                oss_blob::ByteRange::Full,
                &mut buf,
                &mut |chunk: &[u8]| {
                    out.extend_from_slice(chunk);
                    Ok(())
                },
            )
            .map_err(|e| refuse(500, "knn_model_store_failure", e.to_string()))?;
        Ok(out)
    }

    /// The stored model `id` as its document, without the staleness reading
    /// of a request; the caller reserves the buffers it allocates.
    pub(crate) fn model_doc(&self, id: &str) -> Result<Option<Value>, RestError> {
        // ALLOC: one marker buffer, buffer_bytes.
        let mut marker = vec![0u8; self.buffer_bytes];
        // ALLOC: one document buffer, the kind's bound.
        let mut doc = vec![0u8; DocKind::KnnModels.max_doc_bytes()];
        self.stored(id, &mut marker, &mut doc)
    }

    /// Deletes the object of model `id`'s `run`; a failure leaves an orphan
    /// that no document names, never a wrong answer.
    pub(crate) fn delete_blob(&self, id: &str, run: &str) {
        let _ = self.store.delete(&self.blob_key(id, run));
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
        let object_run = crate::knn_model_doc::object_run(&model).map(str::to_owned);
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
        if let Some(run) = object_run {
            self.delete_blob(&id, &run);
        }
        if let Some(hook) = &self.on_delete {
            hook(&id);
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
