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

/// The plugin's fields of model `id`, without its blob.
fn fields(
    id: &str,
    request: &TrainRequest,
    node: &str,
    state: State,
    error: &str,
    now: u64,
) -> Value {
    json!({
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
    let mut head = fields(id, request, node, state, error, now)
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

/// A model blob kept as its own object, named by the document that holds
/// it (ADR 0087 decision 2).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Object<'a> {
    /// The training run that wrote it: part of the object's key.
    pub run: &'a str,
    /// Its length.
    pub bytes: usize,
    /// The CRC-32 its own trailer carries.
    pub crc: u32,
}

/// The largest blob a document carries inline (ADR 0086's per-description
/// cap); a larger one is an [`Object`].
pub(crate) const INLINE_MAX: usize = 1 << 20;

/// The stored document of a created model whose blob is the object `object`:
/// `model_blob` is empty and the document names the object by `run`, with
/// its length and CRC.
pub(crate) fn document_with_object(
    id: &str,
    request: &TrainRequest,
    node: &str,
    object: Object<'_>,
    now: u64,
) -> Vec<u8> {
    let mut doc = fields(id, request, node, State::Created, "", now);
    doc["model_blob"] = Value::from("");
    doc["blob_bytes"] = Value::from(object.bytes);
    doc["blob_crc"] = Value::from(object.crc);
    doc["run"] = Value::from(object.run);
    doc.to_string().into_bytes()
}

/// The object a stored model names, if its blob is one: its run.
pub(crate) fn object_run(model: &Value) -> Option<&str> {
    model["run"]
        .as_str()
        .filter(|_| model["blob_bytes"].is_u64())
}

/// The bytes a [`document`] of a `blob_len`-byte model takes at most.
pub(crate) fn document_bytes(blob_len: usize, error_len: usize) -> usize {
    blob_len
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(error_len.saturating_mul(2))
        .saturating_add(4 << 10)
}

/// How long a model may stay `training` before it reads as failed.
pub(crate) const TRAINING_TIMEOUT_MS: u64 = 3_600_000;

/// Reads a model still `training` after [`TRAINING_TIMEOUT_MS`] as failed,
/// so a node that stopped mid-run leaves nothing waiting forever.
pub(crate) fn read_stale_as_failed(model: &mut Value, now: u64) {
    let started = model["timestamp"].as_str().and_then(parse_iso);
    if model["state"] == "training"
        && started.is_some_and(|at| now.saturating_sub(at) > TRAINING_TIMEOUT_MS)
    {
        model["state"] = Value::from("failed");
        model["error"] = Value::from(
            "Failed to execute training. the training run did not finish within 60 minutes",
        );
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` as milliseconds since the epoch.
// ARITH: every field is at most four digits and the day count is bounded by the year.
#[allow(clippy::arithmetic_side_effects)]
fn parse_iso(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    if b.len() != 24 || !text.ends_with('Z') {
        return None;
    }
    let num = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, min, sec, ms) = (num(11, 13)?, num(14, 16)?, num(17, 19)?, num(20, 23)?);
    // Hinnant's days-from-civil.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(((days * 24 + hour) * 60 + min) * 60_000 + sec * 1000 + ms).ok()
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

/// The bytes of standard padded base64 `text`, or `None` when it is not.
// ARITH: every shift is of a value under 2^24 by 6 bits at most, every index is under the text's length.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn base64_decode(text: &[u8]) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let value = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    // ALLOC: the decoded bytes, three for every four of the text.
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let last = text.len() / 4;
    for (i, quad) in text.as_chunks::<4>().0.iter().enumerate() {
        let pad = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != last) {
            return None;
        }
        let mut n = 0u32;
        for &c in quad.iter().take(4 - pad) {
            n = (n << 6) | value(c)?;
        }
        n <<= 6 * u32::try_from(pad).ok()?;
        let bytes = n.to_be_bytes();
        out.extend_from_slice(bytes.get(1..4 - pad)?);
    }
    Some(out)
}

/// `now` as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
// ARITH: `days` is at most 2^64 / 86.4e6 and every step is bounded by the era's length.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn iso(now: u64) -> String {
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
