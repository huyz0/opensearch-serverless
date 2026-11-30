//! Reads a created model's blob: from the document that holds it inline, or
//! from the object it names (ADR 0087 decision 2).

use oss_format::MAX_MODEL_BLOB_BYTES;
use oss_mem::{MemoryBudget, Pool};
use oss_rest::RestError;

use crate::knn_model_doc::{base64_decode, object_run};
use crate::knn_model_route::KnnModelService;
use crate::route_util::refuse;

fn failure(reason: &str) -> RestError {
    refuse(500, "knn_model_store_failure", reason.to_owned())
}

/// The blob of model `id`, reserving what it takes from `budget`'s request
/// pool: the document buffers while the model is read and the blob while it
/// is held. `None` for a model that is not stored; a model that is not
/// `created` is a 400.
///
/// # Errors
///
/// A failed read, a stored model that is unreadable or whose object does not
/// match the length and checksum its document names, and an exhausted pool.
pub fn load_blob(
    service: &KnnModelService,
    budget: &MemoryBudget,
    id: &str,
) -> Result<Option<Vec<u8>>, RestError> {
    let doc_bytes = oss_format::DocKind::KnnModels
        .max_doc_bytes()
        .saturating_add(service.buffer_bytes());
    let _doc_held = budget
        .try_reserve(Pool::RequestBodies, doc_bytes)
        .map_err(|e| refuse(429, "circuit_breaking_exception", e.to_string()))?;
    let Some(model) = service.model_doc(id)? else {
        return Ok(None);
    };
    if model["state"] != "created" {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("model [{id}] is not created"),
        ));
    }
    if let Some(run) = object_run(&model) {
        let len = model["blob_bytes"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= MAX_MODEL_BLOB_BYTES)
            .ok_or_else(|| failure("a stored model names a blob of an impossible length"))?;
        let _held = budget
            .try_reserve(Pool::RequestBodies, len)
            .map_err(|e| refuse(429, "circuit_breaking_exception", e.to_string()))?;
        let blob = service.get_blob(id, run, len)?;
        let crc = oss_format::parse_model(&blob)
            .map(|v| u64::from(v.crc()))
            .map_err(|e| failure(&e.to_string()))?;
        if blob.len() != len || model["blob_crc"].as_u64() != Some(crc) {
            return Err(failure(
                "a model's object is not the one its document names",
            ));
        }
        return Ok(Some(blob));
    }
    let blob = model["model_blob"]
        .as_str()
        .and_then(|t| base64_decode(t.as_bytes()))
        .ok_or_else(|| failure("a stored model's blob is not base64"))?;
    Ok(Some(blob))
}

#[cfg(test)]
#[path = "knn_model_blob_tests.rs"]
mod tests;
