//! What a node holds for local models: the runtime it may load and the memory each
//! deployed model is charged, reserved before anything loads and returned on undeploy.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::ByteRange;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_ml::local::{
    Embedding, EmbeddingConfig, Similarity, Sparse, init_runtime, load_embedding, load_similarity,
    load_sparse,
};
use oss_ml::torch::Highlighter;
use oss_rest::RestError;
use serde_json::{Map, Value};

use super::{MlService, bad, refuse};

/// A model's charge is its file's bytes times this, for the tensors and the runner's own
/// state: provisional until measured against the runtime.
const OVERHEAD: usize = 2;
/// The default for the most local models one node holds.
pub(super) const MAX_MODELS: usize = 8;

/// A model this node has loaded.
pub(super) enum Loaded {
    /// `TEXT_EMBEDDING`.
    Embedding(Embedding),
    /// `SPARSE_ENCODING`.
    Sparse(Sparse),
    /// `TEXT_SIMILARITY`, a cross-encoder.
    Similarity(Similarity),
    /// `QUESTION_ANSWERING`, a TorchScript sentence highlighter in a worker process.
    Highlighter(Highlighter),
}

/// What a node runs TorchScript models with.
#[derive(Clone, Debug)]
pub struct Torch {
    /// The worker program (`OSS_ML_TORCH_WORKER`).
    pub worker: PathBuf,
    /// The directory holding libtorch's libraries (`OSS_ML_LIBTORCH_PATH`), put on the
    /// worker's loader path.
    pub libtorch: Option<PathBuf>,
}

/// The node's local-model budget and what is charged against it.
pub struct Local {
    budget: MemoryBudget,
    runtime: Option<PathBuf>,
    pub(super) torch: Option<Torch>,
    max_models: usize,
    pub(super) held: Mutex<HashMap<String, Reservation>>,
    pub(super) loaded: Mutex<HashMap<String, Arc<Loaded>>>,
    pub(super) work: PathBuf,
}

impl Local {
    /// Local models charged to `budget`'s models pool, loaded through the runtime
    /// library at `runtime`; with no runtime, local models are refused.
    #[must_use]
    pub fn new(budget: &MemoryBudget, runtime: Option<PathBuf>) -> Self {
        Self {
            budget: budget.clone(),
            runtime,
            torch: None,
            max_models: MAX_MODELS,
            held: Mutex::new(HashMap::new()),
            loaded: Mutex::new(HashMap::new()),
            work: std::env::temp_dir().join("oss-ml"),
        }
    }

    /// TorchScript models run in `torch`'s worker program.
    #[must_use]
    pub fn with_torch(mut self, torch: Torch) -> Self {
        self.torch = Some(torch);
        self
    }

    /// The most models this node holds at once.
    #[must_use]
    pub fn with_max_models(mut self, max: usize) -> Self {
        self.max_models = max;
        self
    }

    /// Bytes charged for a model whose file is `file_bytes` long.
    fn charge_of(file_bytes: u64) -> usize {
        usize::try_from(file_bytes)
            .unwrap_or(usize::MAX)
            .saturating_mul(OVERHEAD)
    }
}

impl MlService {
    /// Refuses local models on a node with no runtime for them.
    pub(super) fn require_runtime(&self) -> Result<(), RestError> {
        match &self.local {
            Some(l) if l.runtime.is_some() || l.torch.is_some() => Ok(()),
            _ => Err(bad(
                "local models need a model runtime, and this node has none: set OSS_ML_ONNX_RUNTIME_PATH",
            )),
        }
    }

    /// Reserves the memory a local model needs; 429 when the pool or the count is full.
    pub(super) fn charge_model(
        &self,
        id: &str,
        model: &Map<String, Value>,
    ) -> Result<(), RestError> {
        self.require_runtime()?;
        let Some(local) = &self.local else {
            return Ok(());
        };
        let mut held = local.held.lock().unwrap_or_else(PoisonError::into_inner);
        if held.contains_key(id) {
            return Ok(());
        }
        if held.len() >= local.max_models {
            return Err(refuse(
                429,
                "circuit_breaking_exception",
                "This node holds the most models it may; undeploy one first",
            ));
        }
        let mut bytes = Local::charge_of(
            model
                .get("model_content_size_in_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
        if model
            .get("model_format")
            .and_then(Value::as_str)
            .is_some_and(|f| f.eq_ignore_ascii_case("TORCH_SCRIPT"))
        {
            bytes = bytes.saturating_add(super::local_torch::WORKER_BASE);
        }
        let reservation = local.budget.try_reserve(Pool::Models, bytes).map_err(|_| {
            refuse(
                429,
                "circuit_breaking_exception",
                "Memory Circuit Breaker is open, please check your resources!",
            )
        })?;
        // ALLOC: one entry a deployed local model, at most max_models.
        held.insert(id.to_owned(), reservation);
        Ok(())
    }

    /// Returns what a model was charged and drops it from memory.
    pub(super) fn release_model(&self, id: &str) {
        if let Some(local) = &self.local {
            local
                .loaded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(id);
            local
                .held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(id);
        }
    }

    /// The model `id` if this node has it loaded.
    pub(super) fn loaded_model(&self, id: &str) -> Option<Arc<Loaded>> {
        let local = self.local.as_ref()?;
        let loaded = local.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        loaded.get(id).map(Arc::clone)
    }

    /// Loads a deployed local model: its chunks are streamed into one file on this node's
    /// disk, which the runtime then reads and which is removed again.
    pub(super) fn load_model(&self, id: &str, model: &Map<String, Value>) -> Result<(), RestError> {
        let local = self
            .local
            .as_ref()
            .ok_or_else(|| bad("no local models here"))?;
        let function = model
            .get("algorithm")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let format = model
            .get("model_format")
            .and_then(Value::as_str)
            .unwrap_or("ONNX");
        if function == "QUESTION_ANSWERING" && format.eq_ignore_ascii_case("TORCH_SCRIPT") {
            return self.load_highlighter(local, id, model);
        }
        if !matches!(
            function,
            "TEXT_EMBEDDING" | "SPARSE_ENCODING" | "TEXT_SIMILARITY"
        ) || !format.eq_ignore_ascii_case("ONNX")
        {
            return Err(refuse(
                501,
                "not_implemented",
                // ALLOC: error path; one message.
                format!("{function} models in {format} are not served by this node yet"),
            ));
        }
        let text = |k: &str, d: &str| {
            model
                .get("model_config")
                .and_then(|c| c.get(k))
                .and_then(Value::as_str)
                .unwrap_or(d)
                .to_owned()
        };
        let normalize = model
            .get("model_config")
            .and_then(|c| c.get("normalize_result"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let runtime = local
            .runtime
            .as_deref()
            .ok_or_else(|| bad("no model runtime"))?;
        init_runtime(runtime).map_err(|e| refuse(500, "status_exception", e))?;
        let total = model
            .get("total_chunks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dir = local.work.join(id);
        let result = self
            .assemble(id, total, &dir)
            .and_then(|file| match function {
                "SPARSE_ENCODING" => load_sparse(&file, &dir).map(Loaded::Sparse),
                "TEXT_SIMILARITY" => load_similarity(&file, &dir).map(Loaded::Similarity),
                _ => EmbeddingConfig::new(
                    &text("model_type", "bert"),
                    &text("pooling_mode", "MEAN"),
                    normalize,
                )
                .and_then(|config| load_embedding(&file, &dir, &config))
                .map(Loaded::Embedding),
            })
            .map_err(|e| {
                refuse(
                    500,
                    "status_exception",
                    format!("Failed to load model: {e}"),
                )
            });
        std::fs::remove_dir_all(&dir).ok();
        let loaded = result?;
        local
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one entry a loaded model, at most max_models.
            .insert(id.to_owned(), Arc::new(loaded));
        Ok(())
    }

    /// Streams chunks `0..total` of model `id` into one file under `dir`.
    pub(super) fn assemble(
        &self,
        id: &str,
        total: u64,
        dir: &std::path::Path,
    ) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let file = dir.join("model.zip");
        let mut out = std::fs::File::create(&file).map_err(|e| e.to_string())?;
        // ALLOC: one buffer a load, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        for n in 0..total {
            let mut sink = |chunk: &[u8]| {
                out.write_all(chunk)
                    .map_err(|_| oss_blob::BlobError::Stream("the work disk is full"))
            };
            self.store
                .get(&self.chunk_key(id, n), ByteRange::Full, &mut buf, &mut sink)
                .map_err(|e| e.to_string())?;
        }
        Ok(file)
    }
}
