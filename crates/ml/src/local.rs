//! Local models: the ONNX Runtime, and a text-embedding model loaded from a stock model
//! file (a zip holding `model.onnx` and `tokenizer.json`).

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use lucene_ml::text_embedding::{Config, Pooling, TextEmbeddingModel};

pub use lucene_ml::text_embedding::Tensor;

/// The most a model's weights may expand to when extracted.
const MAX_MODEL_BYTES: u64 = 4 << 30;
/// The most a tokenizer file may expand to.
const MAX_TOKENIZER_BYTES: u64 = 64 << 20;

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

/// Loads the model in the zip at `file`, extracting its weights into `work` for the
/// runtime to read and removing them once it has.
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
    let loaded = extract(&mut zip, &onnx, &weights).and_then(|()| {
        TextEmbeddingModel::load(&weights, &tokenizer_json, &config.0).map_err(|e| e.to_string())
    });
    // The runtime has read the file by now, or failed to; either way it is not kept.
    std::fs::remove_file(&weights).ok();
    loaded.map(Embedding)
}

/// Reads `from` to its end in chunks, refusing one longer than `max` bytes.
fn read_bounded(mut from: impl Read, max: u64) -> Result<Vec<u8>, String> {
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
fn extract(zip: &mut zip::ZipArchive<File>, name: &str, to: &Path) -> Result<(), String> {
    let mut from = zip
        .by_name(name)
        .map_err(|e| e.to_string())?
        .take(MAX_MODEL_BYTES.saturating_add(1));
    let mut out = File::create(to).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0_u64;
    loop {
        let n = from.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        total = total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        if total > MAX_MODEL_BYTES {
            return Err("the model expands past its bound".into());
        }
        out.write_all(buf.get(..n).unwrap_or_default())
            .map_err(|e| e.to_string())?;
    }
}

#[cfg(test)]
mod tests;
