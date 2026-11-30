//! The document a trained model is stored as in the `knn/models/` set: the
//! plugin's own fields, with the model blob as base64 (ADR 0087 decision 2).

use serde_json::{Value, json};

use crate::knn_train_request::TrainRequest;

/// Where a model is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Training,
    Created,
    Failed,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Training => "training",
            Self::Created => "created",
            Self::Failed => "failed",
        }
    }
}

/// The method as the model's `model_definition` echoes it.
fn definition(request: &TrainRequest) -> Value {
    let encoder = match request.pq {
        None => json!({"name": "flat", "parameters": {}}),
        Some(pq) => json!({
            "name": "pq",
            "parameters": {"m": pq.m, "code_size": pq.code_size},
        }),
    };
    json!({
        "name": "ivf",
        "parameters": {
            "nprobes": request.nprobes,
            "nlist": request.nlist,
            "encoder": encoder,
        },
    })
}

/// The stored document of model `id`, trained on node `node` at `now`
/// (milliseconds since the epoch); `blob` is the model's bytes once it has
/// them, `error` the failure message of a failed one.
pub(crate) fn document(
    id: &str,
    request: &TrainRequest,
    node: &str,
    state: State,
    blob: &[u8],
    error: &str,
    now: u64,
) -> Vec<u8> {
    let mut head = json!({
        "model_id": id,
        "state": state.name(),
        "timestamp": iso(now),
        "description": request.description,
        "error": error,
        "space_type": request.space,
        "dimension": request.dimension,
        "engine": "faiss",
        "training_node_assignment": node,
        "model_definition": definition(request),
        "data_type": "float",
        "compression_level": "1x",
        "model_version": "3.10.0",
    })
    .to_string()
    .into_bytes();
    head.pop();
    let encoded = blob.len().div_ceil(3).saturating_mul(4);
    // ALLOC: the document: its head, the base64 of the blob, and the framing.
    head.reserve(encoded.saturating_add(20));
    head.extend_from_slice(b",\"model_blob\":\"");
    base64(blob, &mut head);
    head.extend_from_slice(b"\"}");
    head
}

/// The bytes a [`document`] of a `blob_len`-byte model takes at most.
pub(crate) fn document_bytes(blob_len: usize, error_len: usize) -> usize {
    blob_len
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(error_len.saturating_mul(2))
        .saturating_add(4 << 10)
}

/// Standard base64 with padding, appended to `out`.
fn base64(bytes: &[u8], out: &mut Vec<u8>) {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (at(0) << 16) | (at(1) << 8) | at(2);
        let pick = |shift: u32| T[((n >> shift) & 63) as usize];
        out.push(pick(18));
        out.push(pick(12));
        out.push(if chunk.len() > 1 { pick(6) } else { b'=' });
        out.push(if chunk.len() > 2 { pick(0) } else { b'=' });
    }
}

/// `now` as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
// ARITH: `days` is at most 2^64 / 86.4e6 and every step is bounded by the era's length.
#[allow(clippy::arithmetic_side_effects)]
fn iso(now: u64) -> String {
    let millis = now % 1000;
    let secs = now / 1000;
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    // Hinnant's civil-from-days.
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
#[path = "knn_model_doc_tests.rs"]
mod tests;
