//! `_predict` on a loaded local model, in stock's `inference_results` shape.

use oss_rest::{JSON, Response, RestError};
use serde_json::{Map, Value};

use super::local::Loaded;
use super::{MlService, bad, refuse};

/// The most texts one predict takes.
const MAX_TEXTS: usize = 128;

fn failed(function: &str, e: impl std::fmt::Display) -> RestError {
    refuse(
        500,
        "status_exception",
        // ALLOC: error path; one message.
        format!("Failed to inference {function} model: {e}"),
    )
}

/// `text_docs`: 1 to [`MAX_TEXTS`] strings.
fn texts_of(body: &Map<String, Value>) -> Result<Vec<String>, RestError> {
    match body.get("text_docs") {
        Some(Value::Array(a)) if !a.is_empty() && a.len() <= MAX_TEXTS => a
            .iter()
            .map(|t| t.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| bad("[text_docs] must hold only strings")),
        _ => Err(bad("[text_docs] must be a list of 1 to 128 texts")),
    }
}

/// A tensor's `name`, `data_type`, `shape` and `data` as stock prints it; floats in
/// their shortest form.
fn tensor_json(name: &str, shape: &[usize], data: &[f32]) -> String {
    let shape = serde_json::to_string(shape).unwrap_or_default();
    let data = serde_json::to_string(data).unwrap_or_default();
    // ALLOC: one tensor's text, bounded by the model's output size.
    format!("{{\"name\":{name:?},\"data_type\":\"FLOAT32\",\"shape\":{shape},\"data\":{data}}}")
}

impl MlService {
    /// What a loaded local model answers `body` with.
    pub(super) fn predict_local(
        model: &Loaded,
        body: &Map<String, Value>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        if let Loaded::Highlighter(m) = model {
            return Self::predict_highlights(m, body, resp);
        }
        let texts = texts_of(body)?;
        // ALLOC: the answer's text, one entry a text (at most 128).
        let mut results = Vec::with_capacity(texts.len());
        match model {
            Loaded::Embedding(m) => {
                for text in &texts {
                    let tensors = m
                        .embed(std::slice::from_ref(text))
                        .map_err(|e| failed("TEXT_EMBEDDING", e))?;
                    let outputs: Vec<String> = tensors
                        .iter()
                        .map(|t| tensor_json("sentence_embedding", &t.shape, &t.data))
                        .collect();
                    results.push(outputs.join(","));
                }
            }
            Loaded::Sparse(m) => {
                let by_id = format_by_id(body)?;
                for text in &texts {
                    let vectors = m
                        .encode(text, by_id)
                        .map_err(|e| failed("SPARSE_ENCODING", e))?;
                    let outputs: Vec<String> = vectors
                        .iter()
                        .map(|v| {
                            // ALLOC: one vector's text, bounded by the vocabulary.
                            let weights: Vec<String> = v
                                .weights
                                .iter()
                                .map(|(k, w)| {
                                    let key = serde_json::to_string(k).unwrap_or_default();
                                    let weight = serde_json::to_string(w).unwrap_or_default();
                                    format!("{key}:{weight}")
                                })
                                .collect();
                            let name = serde_json::to_string(&v.name).unwrap_or_default();
                            format!(
                                "{{\"name\":{name},\"dataAsMap\":{{\"response\":[{{{}}}]}}}}",
                                weights.join(",")
                            )
                        })
                        .collect();
                    results.push(outputs.join(","));
                }
            }
            Loaded::Highlighter(_) => {}
            Loaded::Similarity(m) => {
                let query = body
                    .get("query_text")
                    .and_then(Value::as_str)
                    .filter(|q| !q.is_empty())
                    .ok_or_else(|| bad("[query_text] is required"))?;
                for text in &texts {
                    let tensors = m
                        .score(query, text)
                        .map_err(|e| failed("TEXT_SIMILARITY", e))?;
                    let outputs: Vec<String> = tensors
                        .iter()
                        .map(|t| tensor_json("similarity", &t.shape, &t.data))
                        .collect();
                    results.push(outputs.join(","));
                }
            }
        }
        let body = results
            .iter()
            .map(|outputs| format!("{{\"output\":[{outputs}],\"status_code\":200}}"))
            .collect::<Vec<_>>()
            .join(",");
        resp.send(
            200,
            JSON,
            format!("{{\"inference_results\":[{body}]}}").as_bytes(),
        )
    }
}

/// `sparse_embedding_format`: `WORD` (the default) or `TOKEN_ID`, from the request's
/// `parameters`.
fn format_by_id(body: &Map<String, Value>) -> Result<bool, RestError> {
    match body
        .get("parameters")
        .and_then(|p| p.get("sparse_embedding_format"))
        .and_then(Value::as_str)
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        None | Some("WORD") => Ok(false),
        Some("TOKEN_ID") => Ok(true),
        Some(other) => Err(bad(format!("unsupported sparse_embedding_format {other}"))),
    }
}
