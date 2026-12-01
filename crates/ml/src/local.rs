//! Local models: the ONNX Runtime, and a text-embedding model loaded from a stock model
//! file (a zip holding `model.onnx` and `tokenizer.json`).

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use lucene_ml::sparse_encoding::SparseEncodingModel;
use lucene_ml::text_embedding::{Config, Pooling, TextEmbeddingModel};
use lucene_ml::text_similarity::TextSimilarityModel;

pub use lucene_ml::text_embedding::Tensor;

/// The most a model's weights may expand to when extracted.
const MAX_MODEL_BYTES: u64 = 4 << 30;
/// The most a tokenizer file may expand to.
pub(crate) const MAX_TOKENIZER_BYTES: u64 = 64 << 20;

/// Loads the ONNX Runtime library at `library`, once for the process.
///
/// # Errors
///
/// The library is missing or will not load.
pub fn init_runtime(library: &Path) -> Result<(), String> {
    lucene_ml::runtime::init(library, 0).map_err(|e| e.to_string())
}

/// How an embedding model reads its inputs and outputs.
#[derive(Clone, Debug)]
pub struct EmbeddingConfig(Config);

impl EmbeddingConfig {
    /// `model_config`'s `model_type`, `pooling_mode` and `normalize_result`.
    ///
    /// # Errors
    ///
    /// A pooling mode stock does not have.
    pub fn new(model_type: &str, pooling: &str, normalize: bool) -> Result<Self, String> {
        let pooling = Pooling::from_name(pooling).map_err(|e| e.to_string())?;
        Ok(Self(Config {
            model_type: model_type.to_owned(),
            pooling,
            normalize,
        }))
    }
}

/// A loaded text-embedding model.
pub struct Embedding(TextEmbeddingModel);

impl Embedding {
    /// The embedding of each text, in order.
    ///
    /// # Errors
    ///
    /// The runtime failed on a text.
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Tensor>, String> {
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        self.0.embed(&refs).map_err(|e| e.to_string())
    }
}

/// Opens the model zip at `file`, extracts its weights into `work` for `load` to read, and
/// removes them again whatever `load` did.
fn with_model<T>(
    file: &Path,
    work: &Path,
    load: impl FnOnce(&Path, &[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let mut zip = zip::ZipArchive::new(File::open(file).map_err(|e| e.to_string())?)
        .map_err(|e| format!("the model file is not a zip: {e}"))?;
    let names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok().map(std::borrow::Cow::into_owned))
        .collect();
    let name_of = |suffix: &str| {
        names
            .iter()
            .find(|n| n.rsplit('/').next().is_some_and(|f| f.ends_with(suffix)))
            .cloned()
    };
    let onnx = name_of(".onnx").ok_or("the model file holds no .onnx model")?;
    let tokenizer = name_of("tokenizer.json").ok_or("the model file holds no tokenizer.json")?;
    let tokenizer_json = read_bounded(
        zip.by_name(&tokenizer).map_err(|e| e.to_string())?,
        MAX_TOKENIZER_BYTES,
    )?;
    let weights = work.join("model.onnx");
    let loaded = extract(&mut zip, &onnx, &weights, MAX_MODEL_BYTES)
        .and_then(|()| load(&weights, &tokenizer_json));
    // The runtime has read the file by now, or failed to; either way it is not kept.
    std::fs::remove_file(&weights).ok();
    loaded
}

/// Loads the text-embedding model in the zip at `file`.
///
/// # Errors
///
/// The file is not a zip with a `.onnx` model and a `tokenizer.json`, or the runtime
/// will not load them.
pub fn load_embedding(
    file: &Path,
    work: &Path,
    config: &EmbeddingConfig,
) -> Result<Embedding, String> {
    with_model(file, work, |weights, tokenizer| {
        TextEmbeddingModel::load(weights, tokenizer, &config.0).map_err(|e| e.to_string())
    })
    .map(Embedding)
}

/// A loaded sparse-encoding model.
pub struct Sparse(SparseEncodingModel);

/// One output's sparse vector: its name in the model and its weights by key.
pub struct SparseVector {
    /// The output's name in the model graph.
    pub name: String,
    /// The weights, keyed by token, or by token id when asked.
    pub weights: Vec<(String, f32)>,
}

impl Sparse {
    /// The sparse vector of `text`, keyed by token id when `by_id`, else by token.
    ///
    /// # Errors
    ///
    /// The runtime failed on the text.
    pub fn encode(&self, text: &str, by_id: bool) -> Result<Vec<SparseVector>, String> {
        let outputs = self.0.encode(text, by_id).map_err(|e| e.to_string())?;
        Ok(outputs
            .into_iter()
            .map(|o| SparseVector {
                name: o.name,
                weights: o
                    .weights
                    .into_iter()
                    .map(|w| {
                        let key = if by_id { w.id.to_string() } else { w.token };
                        (key, w.weight)
                    })
                    .collect(),
            })
            .collect())
    }
}

/// Loads the sparse-encoding model in the zip at `file`.
///
/// # Errors
///
/// As [`load_embedding`].
pub fn load_sparse(file: &Path, work: &Path) -> Result<Sparse, String> {
    with_model(file, work, |weights, tokenizer| {
        SparseEncodingModel::load(weights, tokenizer).map_err(|e| e.to_string())
    })
    .map(Sparse)
}

/// A loaded cross-encoder.
pub struct Similarity(TextSimilarityModel);

impl Similarity {
    /// The model's outputs for `query` against `doc`.
    ///
    /// # Errors
    ///
    /// The runtime failed on the pair.
    pub fn score(&self, query: &str, doc: &str) -> Result<Vec<Tensor>, String> {
        self.0.score(query, doc).map_err(|e| e.to_string())
    }
}

/// Loads the cross-encoder in the zip at `file`.
///
/// # Errors
///
/// As [`load_embedding`].
pub fn load_similarity(file: &Path, work: &Path) -> Result<Similarity, String> {
    with_model(file, work, |weights, tokenizer| {
        TextSimilarityModel::load(weights, tokenizer).map_err(|e| e.to_string())
    })
    .map(Similarity)
}

/// Reads `from` to its end in chunks, refusing one longer than `max` bytes.
pub(crate) fn read_bounded(mut from: impl Read, max: u64) -> Result<Vec<u8>, String> {
    let mut all = Vec::new();
    // ALLOC: one chunk buffer a read.
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = from.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(all);
        }
        let seen = u64::try_from(all.len().saturating_add(n)).unwrap_or(u64::MAX);
        if seen > max {
            return Err("the file expands past its bound".into());
        }
        // ALLOC: grows to at most `max`.
        all.extend_from_slice(buf.get(..n).unwrap_or_default());
    }
}

/// Copies one zip entry to `to`, refusing one that expands past the bound.
pub(crate) fn extract(
    zip: &mut zip::ZipArchive<File>,
    name: &str,
    to: &Path,
    max: u64,
) -> Result<(), String> {
    let mut from = zip
        .by_name(name)
        .map_err(|e| e.to_string())?
        .take(max.saturating_add(1));
    let mut out = File::create(to).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0_u64;
    loop {
        let n = from.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        total = total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        if total > max {
            return Err("the model expands past its bound".into());
        }
        out.write_all(buf.get(..n).unwrap_or_default())
            .map_err(|e| e.to_string())?;
    }
}

#[cfg(test)]
mod tests;
