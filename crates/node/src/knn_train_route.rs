//! `POST /_plugins/_knn/models/{id}/_train` and `/models/_train`: the
//! request's checks against the model store and the training index's
//! mapping (docs/specs/knn-plugin-api, ADR 0086).
//!
//! A request that passes every check reserves its memory from the `training`
//! pool (429 when it does not fit), stores the model as `training` and
//! answers its id; a thread then samples the index, trains and stores the
//! model as `created`, or as `failed` with the reason. The training pool
//! bounds the runs, and so the threads.

use std::sync::Arc;

use oss_doc::mapping::{FieldType, Mapping, Value as MappingValue};
use oss_meta::DescriptorStore;
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Value, json};

use oss_mem::{MemoryBudget, Pool};
use oss_reader::knn::sample::Reservoir;

use crate::knn_model_doc::{
    INLINE_MAX, Object, State, document, document_bytes, document_with_object,
};
use crate::knn_model_route::KnnModelService;
use crate::knn_train_job::{JobError, Reserved, ShardVectors, reserve};
use crate::knn_train_request::{TrainRequest, parse};
use crate::route_util::{read_body, refuse};

/// Draws vectors from shards of an index, wherever this node opens them.
pub trait VectorSampler: Send + Sync {
    /// Offers shard `shard` of `index`'s live vectors of `field` to `reservoir`.
    ///
    /// # Errors
    ///
    /// The message of the failure that stopped the read.
    fn sample(
        &self,
        index: &str,
        shard: u32,
        field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), String>;
}

impl<S: oss_blob::BlobStore + 'static> VectorSampler for crate::search::SearchService<S> {
    fn sample(
        &self,
        index: &str,
        shard: u32,
        field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), String> {
        self.sample_vectors(index, shard, field, reservoir)
            .map_err(|e| e.failure.reason)
    }
}

/// One training index's shards, as the job reads them.
struct IndexShards {
    sampler: Arc<dyn VectorSampler>,
    index: String,
    field: String,
    shards: Vec<u32>,
}

impl ShardVectors for IndexShards {
    fn shards(&self) -> Vec<u32> {
        self.shards.clone()
    }

    fn sample(&self, shard: u32, reservoir: &mut Reservoir) -> Result<(), String> {
        self.sampler
            .sample(&self.index, shard, &self.field, reservoir)
    }
}

fn from_job(e: JobError) -> RestError {
    match e {
        JobError::Memory { message, .. } => refuse(429, "circuit_breaking_exception", message),
        JobError::Unsupported(message) => refuse(400, "illegal_argument_exception", message),
        JobError::Failed(message) => refuse(500, "knn_model_store_failure", message),
    }
}

/// The largest training body accepted: a method with its parameters.
const MAX_BODY: usize = 64 * 1024;
const PARAMS: &[&str] = &["master_timeout", "timeout", "filter_path"];

fn invalid(reason: String) -> RestError {
    refuse(
        400,
        "action_request_validation_exception",
        format!("Validation Failed: 1: {reason};"),
    )
}

/// Serves the training routes over the model store and the index descriptors.
pub struct KnnTrainService {
    models: Arc<KnnModelService>,
    descriptors: DescriptorStore,
    buffer_bytes: usize,
    sampler: Arc<dyn VectorSampler>,
    budget: MemoryBudget,
    node: String,
}

impl KnnTrainService {
    /// A service answering for `models`, reading mappings through
    /// `descriptors` and vectors through `sampler`, training within
    /// `budget`'s `training` pool as node `node`.
    pub fn new(
        models: Arc<KnnModelService>,
        descriptors: DescriptorStore,
        buffer_bytes: usize,
        sampler: Arc<dyn VectorSampler>,
        budget: MemoryBudget,
        node: &str,
    ) -> Self {
        Self {
            models,
            descriptors,
            buffer_bytes,
            sampler,
            budget,
            // ALLOC: one copy of the node id, once.
            node: node.to_owned(),
        }
    }

    /// The dimension of `field` in `index`'s mapping and the index's shard
    /// count, or the plugin's refusal.
    fn field_dimension(&self, index: &str, field: &str) -> Result<(i64, Vec<u32>), RestError> {
        // ALLOC: one record buffer a request, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let record = self
            .descriptors
            .get(index, &mut buf)
            .map_err(|e| refuse(500, "knn_model_store_failure", e.to_string()))?
            .ok_or_else(|| invalid(format!("Index \"{index}\" does not exist.")))?;
        let missing = || invalid(format!("Field \"{field}\" does not exist."));
        let text = record.mapping.as_deref().ok_or_else(missing)?;
        let mapping = Mapping::from_descriptor(Some(text)).map_err(|_| missing())?;
        let leaves = mapping.leaves();
        // Training retains its existing refusal of model-mapped inputs.
        if leaves.iter().any(|(_, leaf)| {
            leaf.ty() == FieldType::Knn
                && leaf.get("model_id").and_then(MappingValue::text).is_some()
        }) {
            return Err(missing());
        }
        let leaf = leaves
            .into_iter()
            .find(|(path, leaf)| path == field && leaf.ty() == FieldType::Knn)
            .map(|(_, leaf)| leaf)
            .ok_or_else(missing)?;
        match leaf.get("dimension") {
            Some(MappingValue::Int(d)) => Ok((
                i64::from(*d),
                oss_cluster::routing::IndexRouting::live_of(
                    record.number_of_shards,
                    record.unit_layout,
                ),
            )),
            _ => Err(missing()),
        }
    }

    fn check(&self, id: Option<&str>, request: &TrainRequest) -> Result<Vec<u32>, RestError> {
        if let Some(id) = id
            && self.models.exists(id)?
        {
            return Err(invalid(format!("Model with id=\"{id}\" already exists")));
        }
        let (dimension, shards) =
            self.field_dimension(&request.training_index, &request.training_field)?;
        if dimension != i64::from(request.dimension) {
            return Err(invalid(format!(
                "Field \"{}\" has dimension {dimension}, which is different from dimension specified in the training request: {}",
                request.training_field, request.dimension
            )));
        }
        Ok(shards)
    }

    fn train(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = req.path_param("id").map(std::borrow::Cow::into_owned);
        let raw = read_body(req, MAX_BODY, "the training request is too large")?;
        let body: Value = serde_json::from_slice(&raw).map_err(|e| {
            refuse(
                400,
                "illegal_argument_exception",
                format!("invalid body: {e}"),
            )
        })?;
        let request = parse(&body)?;
        // The body names the index the model trains on: one another
        // serverless cluster holds is refused, never sampled here.
        if crate::settings::clusters_live::concrete(&request.training_index) {
            req.place_item(&request.training_index)
                .map_err(|(status, e)| RestError::exception(status, e))?;
        }
        let shards = self.check(id.as_deref(), &request)?;
        let reserved = reserve(&self.budget, &request).map_err(from_job)?;
        let id = match id {
            Some(id) => id,
            None => fresh_model_id()?,
        };
        let now = crate::clock::now_millis();
        self.models.put(
            &id,
            &document(&id, &request, &self.node, State::Training, &[], "", now),
            true,
        )?;
        let source = IndexShards {
            sampler: Arc::clone(&self.sampler),
            index: request.training_index.clone(),
            field: request.training_field.clone(),
            shards,
        };
        let run = Arc::new(Run {
            models: Arc::clone(&self.models),
            budget: self.budget.clone(),
            node: self.node.clone(),
            id: id.clone(),
            request,
        });
        let thread_run = Arc::clone(&run);
        let spawned = std::thread::Builder::new()
            .name("knn-train".into())
            .spawn(move || thread_run.finish(reserved, &source));
        if let Err(e) = spawned {
            // The closure, and the reservation it held, went with the error.
            run.store(
                State::Failed,
                &[],
                "Failed to execute training. no thread to train on",
            );
            return Err(refuse(500, "knn_model_store_failure", e.to_string()));
        }
        resp.send(
            200,
            oss_rest::JSON,
            json!({"model_id": id}).to_string().as_bytes(),
        )
    }
}

/// One model's training, on its own thread.
struct Run {
    models: Arc<KnnModelService>,
    budget: MemoryBudget,
    node: String,
    id: String,
    request: TrainRequest,
}

impl Run {
    /// Stores the model in `state`; whether it was stored. The document is
    /// charged to the request pool while it is built and written.
    fn store(&self, state: State, blob: &[u8], error: &str) -> bool {
        if state == State::Created && blob.len() > INLINE_MAX {
            return self.store_object(blob);
        }
        let Ok(_held) = self
            .budget
            .try_reserve(Pool::RequestBodies, document_bytes(blob.len(), error.len()))
        else {
            return false;
        };
        let doc = document(
            &self.id,
            &self.request,
            &self.node,
            state,
            blob,
            error,
            crate::clock::now_millis(),
        );
        self.models.put(&self.id, &doc, false).is_ok()
    }

    /// Stores a created model whose blob is its own object: the object
    /// first, then the document that names it, so a document never names an
    /// object that is not there. An object whose document failed is deleted.
    fn store_object(&self, blob: &[u8]) -> bool {
        let Ok(crc) = oss_format::parse_model(blob).map(|v| v.crc()) else {
            return false;
        };
        let Ok(_held) = self
            .budget
            .try_reserve(Pool::RequestBodies, document_bytes(0, 0))
        else {
            return false;
        };
        let Ok(run) = oss_meta::new_id() else {
            return false;
        };
        if self.models.put_blob(&self.id, &run, blob).is_err() {
            return false;
        }
        let object = Object {
            run: &run,
            bytes: blob.len(),
            crc,
        };
        let doc = document_with_object(
            &self.id,
            &self.request,
            &self.node,
            object,
            crate::clock::now_millis(),
        );
        let stored = self.models.put(&self.id, &doc, false).is_ok();
        if !stored {
            self.models.delete_blob(&self.id, &run);
        }
        stored
    }

    /// Stores the end state, trying a few times: a model left `training`
    /// can never be deleted.
    fn store_end(&self, state: State, blob: &[u8], error: &str) {
        for _ in 0..3 {
            if self.store(state, blob, error) {
                return;
            }
        }
        if state == State::Created {
            self.store_end(
                State::Failed,
                &[],
                "Failed to execute training. the model could not be stored",
            );
        }
    }

    /// Samples, trains and stores the end state.
    fn finish(&self, reserved: Reserved, source: &dyn ShardVectors) {
        let trained =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reserved.execute(source)));
        match trained {
            Ok(Ok(blob)) if blob.len() > oss_format::MAX_MODEL_BLOB_BYTES => {
                self.store_end(
                    State::Failed,
                    &[],
                    "Failed to execute training. the trained model is over the 64 MiB size bound; lower nlist or the dimension",
                );
            }
            Ok(Ok(blob)) => self.store_end(State::Created, &blob, ""),
            Ok(Err(e)) => {
                // ALLOC: error path; one message.
                let why = match e {
                    JobError::Failed(m) | JobError::Unsupported(m) => m,
                    JobError::Memory { message, .. } => message,
                };
                self.store_end(
                    State::Failed,
                    &[],
                    &format!("Failed to execute training. {why}"),
                );
            }
            Err(_) => self.store_end(
                State::Failed,
                &[],
                "Failed to execute training. training stopped unexpectedly",
            ),
        }
    }
}

/// The training routes.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<KnnTrainService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/_plugins/_knn/models/{id}/_train",
        "/_plugins/_knn/models/_train",
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Post,
            path,
            PARAMS,
            move |q: &mut Request<'_>, r: &mut Response<'_>| service.train(q, r),
        )?;
    }
    Ok(router)
}

/// Mounts the model routes, served while the node's k-NN switch is on.
pub(crate) fn mount(
    router: Router,
    store: &Arc<dyn oss_blob::BlobStore>,
    config: &crate::assemble::Config,
    cache: Option<&Arc<crate::knn_model_cache::ModelCache>>,
) -> Result<Router, crate::assemble::AssembleError> {
    use crate::assemble::AssembleError;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| AssembleError::Store(e.to_string()))?;
    let refs = Arc::new(crate::knn_model_refs::ModelRefs::new(
        store,
        &config.base,
        config.pit_buffer_bytes,
    ));
    let mut service = KnnModelService::new(store, &config.base, config.pit_buffer_bytes)
        .with_refs(refs, descriptors);
    if let Some(cache) = cache {
        let cache = Arc::clone(cache);
        service = service.with_delete_hook(Arc::new(move |id| cache.forget(id)));
    }
    let models = Arc::new(service);
    let router = router.gated(Some(Arc::clone(&config.live.knn)));
    router
        .mount_for("knn", |router| {
            crate::knn_model_route::routes(router, &models)
        })
        .map(|router| router.gated(None))
        .map_err(AssembleError::Route)
}

/// Mounts the training routes, served while the node's k-NN switch is on, training
/// over `sampler` within `budget`'s `training` pool.
pub(crate) fn mount_training(
    router: Router,
    store: &Arc<dyn oss_blob::BlobStore>,
    config: &crate::assemble::Config,
    budget: &MemoryBudget,
    sampler: Arc<dyn VectorSampler>,
) -> Result<Router, crate::assemble::AssembleError> {
    use crate::assemble::AssembleError;
    let models = Arc::new(KnnModelService::new(
        store,
        &config.base,
        config.pit_buffer_bytes,
    ));
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| AssembleError::Store(e.to_string()))?;
    let train = KnnTrainService::new(
        models,
        descriptors,
        config.pit_buffer_bytes,
        sampler,
        budget.clone(),
        &config.node_id,
    );
    let router = router.gated(Some(Arc::clone(&config.live.knn)));
    router
        .mount_for("knn", |router| routes(router, &Arc::new(train)))
        .map(|router| router.gated(None))
        .map_err(AssembleError::Route)
}

/// A new model id: random, and never one a model name may not be (`_`, `-` or
/// `.` first), which about one id in 21 would be.
fn fresh_model_id() -> Result<String, RestError> {
    for _ in 0..16 {
        let id = oss_meta::new_id()
            .map_err(|e| refuse(500, "knn_model_store_failure", e.to_string()))?;
        if !id.starts_with(['_', '-', '.']) {
            return Ok(id);
        }
    }
    Err(refuse(
        500,
        "knn_model_store_failure",
        "no usable id after 16 tries".to_owned(),
    ))
}
