//! Deploying and predicting a TorchScript sentence-highlighting model (`QUESTION_ANSWERING`):
//! the file is unpacked to a work directory, a worker process loads the module from it
//! (docs/adr/0096), and the directory is removed again.

use std::process::Command;
use std::sync::Arc;

use oss_ml::torch::{HighlightConfig, Highlighter, unpack};
use oss_rest::{JSON, Response, RestError};
use serde_json::{Map, Value, json};

use super::local::{Loaded, Local};
use super::torch::{BUSY, CALL_TIMEOUT, LOAD_TIMEOUT, Worker};
use super::{MlService, bad, refuse};

/// What a model's file is charged beside its size: libtorch's own memory in the worker,
/// provisional until measured.
pub(super) const WORKER_BASE: usize = 256 << 20;

/// `key` of the model's configuration, looked up beside `additional_config` as stock does.
fn config_of<'a>(config: &'a Value, key: &str) -> Option<&'a Value> {
    config
        .get("additional_config")
        .and_then(|a| a.get(key))
        .or_else(|| config.get(key))
}

/// The cut a model's configuration asks of the tokenizer.
fn highlight_config(config: &Value) -> Result<HighlightConfig, RestError> {
    let number = |key: &str, default: usize| match config_of(config, key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| bad(format!("{key} must be a non-negative number"))),
    };
    let flag = |key: &str, default: bool| {
        config_of(config, key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    };
    let defaults = HighlightConfig::default();
    Ok(HighlightConfig {
        max_length: number("token_max_length", defaults.max_length)?,
        stride: number("token_overlap_stride", defaults.stride)?,
        overflowing: flag("with_overflowing_tokens", true),
        padding: flag("padding", false),
    })
}

impl MlService {
    /// Loads the highlighter of model `id` into a worker process and keeps it.
    pub(super) fn load_highlighter(
        &self,
        local: &Local,
        id: &str,
        model: &Map<String, Value>,
    ) -> Result<(), RestError> {
        let torch = local.torch.as_ref().ok_or_else(|| {
            bad("TorchScript models need a worker, and this node has none: set OSS_ML_TORCH_WORKER")
        })?;
        let config = model.get("model_config").cloned().unwrap_or(Value::Null);
        let model_type = config.get("model_type").and_then(Value::as_str);
        if !model_type.is_some_and(|t| t.eq_ignore_ascii_case("sentence_highlighting")) {
            return Err(bad(
                "this node serves the sentence_highlighting question answering model only",
            ));
        }
        let config = highlight_config(&config)?;
        let total = model
            .get("total_chunks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dir = local.work.join(id);
        let failed = |e: String| {
            refuse(
                500,
                "status_exception",
                format!("Failed to load model: {e}"),
            )
        };
        let result = self
            .assemble(id, total, &dir)
            .and_then(|file| unpack(&file, &dir))
            .and_then(|unpacked| {
                let mut command = Command::new(&torch.worker);
                command.env_clear().current_dir(std::env::temp_dir());
                if let Some(libs) = &torch.libtorch {
                    command.env("LD_LIBRARY_PATH", libs);
                }
                let worker = Worker::start(command, &unpacked.module, LOAD_TIMEOUT, CALL_TIMEOUT)?;
                Highlighter::new(Box::new(worker), &unpacked.tokenizer, config)
            });
        std::fs::remove_dir_all(&dir).ok();
        let highlighter = result.map_err(failed)?;
        local
            .loaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            // ALLOC: one entry a loaded model, at most max_models.
            .insert(id.to_owned(), Arc::new(Loaded::Highlighter(highlighter)));
        Ok(())
    }

    /// `question` and `context` of a `QUESTION_ANSWERING` predict, answered in stock's
    /// `highlights` shape.
    pub(super) fn predict_highlights(
        model: &Highlighter,
        body: &Map<String, Value>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let text = |key: &str, missing: &'static str| -> Result<&str, RestError> {
            match body.get(key) {
                Some(Value::String(s)) if !s.is_empty() => Ok(s),
                None | Some(Value::Null) | Some(Value::String(_)) => Err(bad(missing)),
                _ => Err(refuse(
                    500,
                    "status_exception",
                    "Cannot invoke \"org.opensearch.ml.common.input.MLInput.setAlgorithm(org.opensearch.ml.common.FunctionName)\" because \"mlInput\" is null",
                )),
            }
        };
        let question = text("question", "Question is not provided")?;
        let context = text("context", "Context is not provided")?;
        let hits = model.highlight(question, context).map_err(|e| {
            if e == BUSY {
                refuse(429, "es_rejected_execution_exception", BUSY)
            } else {
                // ALLOC: error path; one message.
                refuse(
                    500,
                    "status_exception",
                    format!("Failed to inference QUESTION_ANSWERING model: {e}"),
                )
            }
        })?;
        // ALLOC: the answer, one entry a highlighted sentence of a bounded context.
        let highlights: Vec<Value> = hits
            .iter()
            .map(
                |h| json!({"text": h.text, "position": h.position, "start": h.start, "end": h.end}),
            )
            .collect();
        let out = json!({"inference_results": [{"output": [
            {"name": "highlights", "dataAsMap": {"highlights": highlights}}
        ]}]});
        resp.send(200, JSON, out.to_string().as_bytes())
    }
}
