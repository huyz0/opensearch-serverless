//! `data_type: binary` fields: the plugin's checks of the space, the dimension
//! and the method (3.10, recorded in fixtures/compat/knn-options/knn-binary.json).
//! The vectors are stored as Lucene byte vectors with Hamming distance, whatever
//! engine the mapping names.

use super::error::MappingError;
use super::knn::{KnnMethod, check_dimension, check_int_param, check_set};

/// The checks `TypeParser.parse` makes on a binary field once every parameter
/// is read; returns the method the field keeps (none for a field with no method).
///
/// # Errors
///
/// The plugin's exceptions, or unsupported for a valid method this writer does not index.
pub(super) fn resolve(
    name: &str,
    dimension: i32,
    method: Option<&KnnMethod>,
    top_space: &str,
) -> Result<Option<KnnMethod>, MappingError> {
    check_set(name, dimension)?;
    let top = (top_space != "undefined").then_some(top_space);
    for space in method
        .and_then(|m| m.space.as_deref())
        .into_iter()
        .chain(top)
    {
        if space != "hamming" {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Space type [{space}] is not supported with [binary] data type"
            )));
        }
    }
    if dimension % 8 != 0 {
        return Err(MappingError::validation(
            "Validation Failed: 1: Dimension should be multiply of 8 for binary vector data type;",
        ));
    }
    let engine = method.and_then(|m| m.engine.as_deref()).unwrap_or("faiss");
    check_dimension(dimension, engine)?;
    let Some(method) = method else {
        return Ok(None);
    };
    if method.name != "hnsw" {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::unsupported(&format!(
            "knn_vector binary method [{}]",
            method.name
        )));
    }
    match method.engine.as_deref() {
        None | Some("lucene" | "faiss") => {}
        Some(_) => {
            return Err(MappingError::illegal_argument(
                super::knn_faiss::NMSLIB_REFUSED,
            ));
        }
    }
    let mut resolved = method.clone();
    resolved.space = Some("hamming".to_owned());
    if let Some(params) = &method.params {
        for (key, value) in params {
            match key.as_str() {
                "m" | "ef_construction" | "ef_search" => check_int_param(key, value)?,
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                other => {
                    return Err(MappingError::unsupported(&format!(
                        "knn_vector binary method parameter [{other}]"
                    )));
                }
            }
        }
    }
    if let Some(params) = resolved.params.as_mut() {
        params.sort_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(Some(resolved))
}
