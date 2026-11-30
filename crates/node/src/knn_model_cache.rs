//! The trained models resident on this node: each model's centroids and
//! codebooks once, shared by every index that maps it, in the `knn_models`
//! pool (ADR 0087 decision 3).
//!
//! A model is read on first use ([`load_blob`]), made the engine's shared
//! model ([`resident`]) and registered with the engine so the segments
//! written under it can be read. Its resident bytes are charged to the pool;
//! when the pool cannot hold a model, the least recently used models no
//! search or writer holds are closed, and a model that still does not fit is
//! a 429. A model that is replaced or deleted is [`ModelCache::forget`]ten.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lucene_index::ivf_vectors::{register_model, unregister_model};
use lucene_ivf::SharedModel;
use oss_doc::lucene::ModelLookup;
use oss_doc::mapping::MappingError;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_rest::RestError;

use crate::knn_model_blob::load_blob;
use crate::knn_model_resident::resident;
use crate::knn_model_route::KnnModelService;
use crate::route_util::refuse;

/// One resident model: the pool bytes it holds and when it was last used.
struct Entry {
    model: Arc<SharedModel>,
    _held: Reservation,
    used: u64,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    clock: u64,
}

/// The node's resident models.
pub struct ModelCache {
    service: KnnModelService,
    budget: Arc<MemoryBudget>,
    state: Mutex<State>,
}

/// Whether no search or writer holds `entry`'s model: only the cache does,
/// and the engine's registry when it holds this very model.
fn idle(id: &str, entry: &Entry) -> bool {
    let registered = lucene_index::ivf_vectors::model(id);
    let registry_holds = registered
        .as_ref()
        .is_some_and(|r| Arc::ptr_eq(r, &entry.model));
    // The lookup above holds one clone besides the registry's.
    let others = if registry_holds { 2 } else { 0 };
    Arc::strong_count(&entry.model).saturating_sub(others) <= 1
}

impl ModelCache {
    /// A cache reading models through `service`, charging `budget`'s
    /// `knn_models` pool.
    pub fn new(service: KnnModelService, budget: Arc<MemoryBudget>) -> Self {
        Self {
            service,
            budget,
            state: Mutex::new(State::default()),
        }
    }

    /// The shared model `id`, read on first use. `None` for a model that is
    /// not stored.
    ///
    /// # Errors
    ///
    /// A model that is not `created` (400), an unreadable one (500), and a
    /// pool that cannot hold it (429).
    pub fn get(&self, id: &str) -> Result<Option<Arc<SharedModel>>, RestError> {
        if let Some(model) = self.touch(id) {
            return Ok(Some(model));
        }
        let Some(blob) = load_blob(&self.service, &self.budget, id)? else {
            return Ok(None);
        };
        let model = resident(id, &blob).map_err(|e| {
            // ALLOC: error path; one message.
            refuse(500, "knn_model_store_failure", e)
        })?;
        drop(blob);
        let bytes = model.resident_bytes();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get(id) {
            // A concurrent first use won: share its model.
            return Ok(Some(Arc::clone(&entry.model)));
        }
        let held = self.reserve(&mut state, bytes)?;
        register_model(Arc::clone(&model));
        state.clock = state.clock.saturating_add(1);
        let used = state.clock;
        // ALLOC: one entry a resident model, bounded by the pool.
        state.entries.insert(
            id.to_owned(),
            Entry {
                model: Arc::clone(&model),
                _held: held,
                used,
            },
        );
        Ok(Some(model))
    }

    /// Closes the model `id`, after its replacement or its delete.
    pub fn forget(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.entries.remove(id).is_some() {
            unregister_model(id);
        }
    }

    /// How many models are resident.
    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    /// Whether no model is resident.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn touch(&self, id: &str) -> Option<Arc<SharedModel>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.clock = state.clock.saturating_add(1);
        let clock = state.clock;
        let entry = state.entries.get_mut(id)?;
        entry.used = clock;
        Some(Arc::clone(&entry.model))
    }

    /// `bytes` of the pool, closing idle models, least recently used first,
    /// until they fit.
    fn reserve(&self, state: &mut State, bytes: usize) -> Result<Reservation, RestError> {
        loop {
            if let Ok(held) = self.budget.try_reserve(Pool::KnnModels, bytes) {
                return Ok(held);
            }
            let idle = state
                .entries
                .iter()
                .filter(|(id, e)| idle(id, e))
                .min_by_key(|(_, e)| e.used)
                .map(|(id, _)| id.clone());
            let Some(id) = idle else {
                return Err(refuse(
                    429,
                    "circuit_breaking_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "a model of {bytes} bytes does not fit the knn_models pool of {} bytes; raise OSS_KNN_MODELS_MB",
                        self.budget.limit(Pool::KnnModels)
                    ),
                ));
            };
            state.entries.remove(&id);
            unregister_model(&id);
        }
    }
}

impl ModelLookup for ModelCache {
    fn model(&self, id: &str) -> Result<Arc<SharedModel>, MappingError> {
        match self.get(id) {
            Ok(Some(model)) => Ok(model),
            Ok(None) => Err(MappingError::illegal_argument(&format!(
                "Model \"{id}\" does not exist"
            ))),
            // ALLOC: error path; one message.
            Err(e) => Err(MappingError::illegal_state(&format!(
                "model [{id}] could not be loaded: {}",
                e.as_exception().map_or("", |x| x.reason())
            ))),
        }
    }
}

impl oss_reader::knn::models::ModelLoader for ModelCache {
    fn load(&self, id: &str) -> Result<(), String> {
        match self.get(id) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(format!("model [{id}] does not exist")),
            Err(e) => Err(format!(
                "model [{id}] could not be loaded: {}",
                e.as_exception().map_or("", |x| x.reason())
            )),
        }
    }
}

/// Builds the node's model cache when k-NN is on and hands it to the
/// searches (which load the models a shard's mapping names before opening
/// its segments) and to the writer (which does so before indexing).
pub(crate) fn wire(
    config: &crate::assemble::Config,
    store: &Arc<dyn oss_blob::BlobStore>,
    budget: &MemoryBudget,
    role: &crate::writer::WriterRole,
) -> Option<Arc<ModelCache>> {
    if !config.knn {
        return None;
    }
    let service = KnnModelService::new(store, &config.base, config.pit_buffer_bytes);
    let cache = Arc::new(ModelCache::new(service, Arc::new(budget.clone())));
    let loader: Arc<dyn oss_reader::knn::models::ModelLoader> = cache.clone();
    oss_reader::knn::models::install(&loader);
    role.set_models(Arc::clone(&cache) as _);
    Some(cache)
}

#[cfg(test)]
#[path = "knn_model_cache_tests.rs"]
mod tests;
