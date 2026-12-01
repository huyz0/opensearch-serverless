//! A TorchScript sentence-highlighting model whose forward pass runs somewhere else: the
//! zip is unpacked here, the tokenizer and the highlighting are `lucene-ml`'s, and each
//! forward call goes through a [`Forward`] the caller implements (a worker process, in
//! `oss-node`; this crate does no process I/O).

use std::fs::File;
use std::path::{Path, PathBuf};

use lucene_ml::question_answering::HighlighterModel;
use lucene_ml::torchscript::{Data as ModelData, Input, TorchOutput, TorchScript};
use lucene_ml::{MlError, Result as ModelResult};

pub use lucene_ml::question_answering::{Config as HighlightConfig, Highlight};

use crate::local::{MAX_TOKENIZER_BYTES, extract, read_bounded};
use crate::torch_proto::{Data, Out};

/// The most a TorchScript file may expand to.
const MAX_MODULE_BYTES: u64 = 4 << 30;

/// Runs one forward pass of a loaded module.
pub trait Forward: Send + Sync {
    /// The module's outputs for `inputs`, each a named `[1, len]` int64 array.
    ///
    /// # Errors
    ///
    /// The pass failed: the text says why.
    fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String>;
}

/// What a TorchScript model zip holds.
#[derive(Debug)]
pub struct Unpacked {
    /// The extracted module file.
    pub module: PathBuf,
    /// The tokenizer file's bytes.
    pub tokenizer: Vec<u8>,
}

/// Extracts the `.pt` module of the zip at `file` into `work` and reads its `tokenizer.json`.
///
/// # Errors
///
/// The file is not a zip holding a `.pt` module and a `tokenizer.json`, or one expands past
/// its bound.
pub fn unpack(file: &Path, work: &Path) -> Result<Unpacked, String> {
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
    let module = name_of(".pt").ok_or("the model file holds no .pt module")?;
    let tokenizer = name_of("tokenizer.json").ok_or("the model file holds no tokenizer.json")?;
    let tokenizer = read_bounded(
        zip.by_name(&tokenizer).map_err(|e| e.to_string())?,
        MAX_TOKENIZER_BYTES,
    )?;
    let path = work.join("model.pt");
    extract(&mut zip, &module, &path, MAX_MODULE_BYTES)?;
    Ok(Unpacked {
        module: path,
        tokenizer,
    })
}

/// A [`Forward`] as `lucene-ml` runs a module.
struct Module(Box<dyn Forward>);

impl TorchScript for Module {
    fn forward(&self, inputs: &[Input<'_>]) -> ModelResult<Vec<TorchOutput>> {
        let named: Vec<(String, Vec<i64>)> = inputs
            .iter()
            .map(|i| (i.name.to_owned(), i.values.to_vec()))
            .collect();
        let outs = self.0.forward(&named).map_err(MlError::Model)?;
        Ok(outs
            .into_iter()
            .map(|o| TorchOutput {
                name: o.name,
                group: o.group,
                shape: o.shape.into_iter().map(|d| d as usize).collect(),
                data: match o.data {
                    Data::I64(v) => ModelData::I64(v),
                    Data::F32(v) => ModelData::F32(v),
                },
            })
            .collect())
    }
}

/// A loaded sentence-highlighting model.
pub struct Highlighter(HighlighterModel);

impl Highlighter {
    /// A highlighter over `module` with the tokenizer file `tokenizer`.
    ///
    /// # Errors
    ///
    /// The tokenizer will not parse, or the configuration is out of range.
    pub fn new(
        module: Box<dyn Forward>,
        tokenizer: &[u8],
        config: HighlightConfig,
    ) -> Result<Self, String> {
        HighlighterModel::torchscript(Box::new(Module(module)), tokenizer, config)
            .map(Self)
            .map_err(|e| e.to_string())
    }

    /// The sentences of `context` that answer `question`, in context order.
    ///
    /// # Errors
    ///
    /// The tokenizer or the module failed.
    pub fn highlight(&self, question: &str, context: &str) -> Result<Vec<Highlight>, String> {
        self.0
            .highlight(question, context)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests;
