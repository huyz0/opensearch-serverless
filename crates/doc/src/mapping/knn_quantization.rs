//! `mode` and `compression_level` on a `knn_vector` field: parsed and kept as
//! written, serving full-precision vectors.

use super::error::MappingError;
use super::json::Json;
use super::{Leaf, Value};

/// Reads `mode`: `in_memory` and `on_disk` are kept as written and serve full-precision
/// vectors ([knn-plugin-api](../../../docs/specs/knn-plugin-api/SPEC.md) AC-39).
///
/// # Errors
///
/// The plugin's message for another value; a different casing is unsupported, not guessed.
pub(super) fn parse_mode(node: &Json) -> Result<String, MappingError> {
    let text = node.java_string();
    match text.as_str() {
        "in_memory" | "on_disk" => Ok(text),
        _ if matches!(text.to_ascii_lowercase().as_str(), "in_memory" | "on_disk") => Err(
            MappingError::unsupported("knn_vector mode written in another case"),
        ),
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        _ => Err(MappingError::mapper_parsing(&format!(
            "Unknown value [{text}] for field [mode] - accepted values are [null, in_memory, on_disk]"
        ))),
    }
}

/// Reads `compression_level`, kept as written; no level quantizes (AC-39).
///
/// # Errors
///
/// The plugin's message for another value.
pub(super) fn parse_compression(node: &Json) -> Result<String, MappingError> {
    let text = node.java_string();
    match text.as_str() {
        "" | "1x" | "2x" | "4x" | "8x" | "16x" | "32x" => Ok(text),
        _ if matches!(
            text.to_ascii_lowercase().as_str(),
            "1x" | "2x" | "4x" | "8x" | "16x" | "32x"
        ) =>
        {
            Err(MappingError::unsupported(
                "knn_vector compression_level written in another case",
            ))
        }
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        _ => Err(MappingError::mapper_parsing(&format!(
            "Unknown value [{text}] for field [compression_level] - accepted values are [, 1x, 2x, 4x, 8x, 16x, 32x]"
        ))),
    }
}

/// Combinations of `mode` or `compression_level` the stock recording does not show are
/// refused as unsupported; the one it refuses is refused with its message.
pub(super) fn check_quantization_params(name: &str, leaf: &Leaf) -> Result<(), MappingError> {
    let mode = leaf.get("mode").and_then(Value::text).is_some();
    let level = leaf
        .get("compression_level")
        .and_then(Value::text)
        .is_some();
    if !mode && !level {
        return Ok(());
    }
    let kind = match leaf.get("data_type") {
        Some(Value::Str(t)) => t.as_str(),
        _ => "float",
    };
    if mode && kind == "BYTE" {
        // ALLOC: error path; a name bounded by the mapping.
        return Err(MappingError::mapper_parsing(&format!(
            "Mode cannot be used for non-float data type for field {name}"
        ))
        .failed_to_parse());
    }
    let encoder = matches!(leaf.get("method"), Some(Value::Method(m)) if m.params.as_ref().is_some_and(|p| p.iter().any(|(k, _)| k == "encoder")));
    if kind != "float" || encoder || leaf.get("model_id").and_then(Value::text).is_some() {
        // ALLOC: error path; a name bounded by the mapping.
        return Err(MappingError::unsupported(&format!(
            "[mode] or [compression_level] with this vector shape on field [{name}]"
        )));
    }
    Ok(())
}
