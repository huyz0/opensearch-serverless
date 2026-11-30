//! What a node holds for local models: the runtime it may load and the memory each
//! deployed model is charged, reserved before anything loads and returned on undeploy.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::ByteRange;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_ml::local::{Embedding, EmbeddingConfig, init_runtime, load_embedding};
use oss_rest::RestError;
use serde_json::{Map, Value};

use super::{MlService, bad, refuse};

/// A model's charge is its file's bytes times this, for the tensors and the runner's own
/// state: provisional until measured against the runtime.
const OVERHEAD: usize = 2;
/// The default for the most local models one node holds.
pub(super) const MAX_MODELS: usize = 8;

/// The node's local-model budget and what is charged against it.
pub struct Local {
    budget: MemoryBudget,
    runtime: Option<PathBuf>,
    max_models: usize,
    held: Mutex<HashMap<String, Reservation>>,
    loaded: Mutex<HashMap<String, Arc<Embedding>>>,
    work: PathBuf,
}

impl Local {
    /// Local models charged to `budget`'s models pool, loaded through the runtime
    /// library at `runtime`; with no runtime, local models are refused.
    #[must_use]
    pub fn new(budget: &MemoryBudget, runtime: Option<PathBuf>) -> Self {
        Self {
            budget: budget.clone(),
            runtime,
            max_models: MAX_MODELS,
            held: Mutex::new(HashMap::new()),
            loaded: Mutex::new(HashMap::new()),
            work: std::env::temp_dir().join("oss-ml"),
        }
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
            Some(l) if l.runtime.is_some() => Ok(()),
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
        let bytes = Local::charge_of(
            model
                .get("model_content_size_in_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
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
    pub(super) fn loaded_embedding(&self, id: &str) -> Option<Arc<Embedding>> {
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
        if function != "TEXT_EMBEDDING" || !format.eq_ignore_ascii_case("ONNX") {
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
        let config = EmbeddingConfig::new(
            &text("model_type", "bert"),
            &text("pooling_mode", "MEAN"),
            normalize,
        )
        .map_err(bad)?;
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
            .and_then(|file| load_embedding(&file, &dir, &config))
            .map_err(|e| {
                refuse(
                    500,
                    "status_exception",
                    format!("Failed to load model: {e}"),
                )
            });
        std::fs::remove_dir_all(&dir).ok();
        let embedding = result?;
        local
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one entry a loaded model, at most max_models.
            .insert(id.to_owned(), Arc::new(embedding));
        Ok(())
    }

    /// Streams chunks `0..total` of model `id` into one file under `dir`.
    fn assemble(&self, id: &str, total: u64, dir: &std::path::Path) -> Result<PathBuf, String> {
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

/// The most texts one predict embeds.
const MAX_TEXTS: usize = 128;

impl MlService {
    /// A loaded text-embedding model's answer to `text_docs`, one result a text, in stock's
    /// shape.
    pub(super) fn predict_embedding(
        model: &Embedding,
        body: &Map<String, Value>,
        resp: &mut oss_rest::Response<'_>,
    ) -> Result<(), RestError> {
        let texts: Vec<String> = match body.get("text_docs") {
            Some(Value::Array(a)) if !a.is_empty() && a.len() <= MAX_TEXTS => a
                .iter()
                .map(|t| t.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| bad("[text_docs] must hold only strings"))?,
            _ => return Err(bad("[text_docs] must be a list of 1 to 128 texts")),
        };
        let mut out = String::from("{\"inference_results\":[");
        for (i, text) in texts.iter().enumerate() {
            let tensor = model
                .embed(std::slice::from_ref(text))
                .map_err(|e| {
                    refuse(
                        500,
                        "status_exception",
                        format!("Failed to inference TEXT_EMBEDDING model: {e}"),
                    )
                })?
                .into_iter()
                .next()
                .ok_or_else(|| refuse(500, "status_exception", "the model gave no output"))?;
            if i > 0 {
                out.push(',');
            }
            let data = serde_json::to_string(&tensor.data).unwrap_or_default();
            let shape = serde_json::to_string(&tensor.shape).unwrap_or_default();
            out.push_str(&format!(
                "{{\"output\":[{{\"name\":\"sentence_embedding\",\"data_type\":\"FLOAT32\",\"shape\":{shape},\"data\":{data}}}],\"status_code\":200}}"
            ));
        }
        out.push_str("]}");
        resp.send(200, oss_rest::JSON, out.as_bytes())
    }
}
