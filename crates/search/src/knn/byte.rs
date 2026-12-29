//! `data_type: byte` fields: the check of a query vector and the target a search runs.

use lucene_search::knn_search::KnnTarget;

use super::{Knn, illegal};
use crate::failure::Failure;
use crate::lucene_query::QueryContext;

/// `KNNQueryBuilder`'s check of a byte field's query vector: whole numbers within the byte range.
pub(super) fn check_query(knn: &Knn, binary: bool) -> Result<(), Failure> {
    let ty = if binary { "binary" } else { "byte" };
    let field = || {
        // ALLOC: error path; one message.
        format!("[data_type] field was set as [{ty}] in index mapping. But, KNN vector values")
    };
    if knn.vector.iter().any(|c| c.fract() != 0.0) {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "{} are floats instead of byte integers",
            field()
        )));
    }
    if knn.vector.iter().any(|c| !(-128.0..=127.0).contains(c)) {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "{} are not within in the byte range [-128, 127]",
            field()
        )));
    }
    Ok(())
}

/// Whether a `knn` query's vector leaves a half float field's FP16 range;
/// the plugin's script takes any float.
pub(super) fn half_float_out_of_range(knn: &Knn, field: crate::mapping::KnnField) -> bool {
    field.half_float && knn.script_space.is_none() && knn.vector.iter().any(|c| c.abs() > 65504.0)
}

/// The query vector as the field stores its vectors: bytes for a byte field.
pub(super) fn target_of(knn: &Knn, cx: &QueryContext<'_>) -> KnnTarget {
    let byte = cx
        .mapping
        .get(&knn.field)
        .and_then(|f| f.knn)
        .is_some_and(|f| f.byte);
    if byte {
        // `check_byte_query` held every component whole and within the byte range.
        #[allow(clippy::cast_possible_truncation)]
        // ALLOC: one query vector, at most the dimension.
        KnnTarget::Byte(knn.vector.iter().map(|c| *c as i8 as u8).collect())
    } else {
        KnnTarget::Float(knn.vector.clone())
    }
}
