//! `method_parameters` over an `extended` field: `nprobes` for `ivf` and
//! `ef_search` for `disk_hnsw`, each reaching the native search it names.

use super::{Engine, Failure, Knn, MethodParameters, Mode, illegal, mode_name};
use crate::dsl::queries::knn::MAX_K;
use crate::mapping::KnnField;

/// The method's name in the messages.
fn method_name(field: KnnField) -> &'static str {
    if field.disk_hnsw { "disk_hnsw" } else { "ivf" }
}

/// Whether `method` holds only what `field`'s method takes, in range.
///
/// # Errors
///
/// A parameter the method does not have, or a value outside `1..=MAX_K`.
pub(super) fn check(knn: &Knn, method: &MethodParameters, field: KnnField) -> Result<(), Failure> {
    let (unknown, named, value) = if field.disk_hnsw {
        (method.nprobes.is_some(), "nprobes", method.ef_search)
    } else {
        (method.ef_search.is_some(), "ef_search", method.nprobes)
    };
    if unknown {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "Parameters not valid for [EXTENDED]:[{}]:[{}] combination: [Validation Failed: 1: \
             Unknown parameter '{named}' found;]",
            method_name(field),
            mode_name(&knn.mode)
        )));
    }
    if value.is_some_and(|n| usize::try_from(n).is_ok_and(|n| n > MAX_K)) {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "a [{}] over {MAX_K} is not served by this node yet",
            if field.disk_hnsw {
                "ef_search"
            } else {
                "nprobes"
            }
        )));
    }
    Ok(())
}

/// The clusters a top-k search probes in each segment of an `ivf` field or a
/// model field (`model`); 0 lets each segment probe what it calibrated.
pub(super) fn nprobes(knn: &Knn, field: KnnField, model: bool) -> usize {
    let native = field.engine == Engine::Extended && !field.disk_hnsw;
    if !(model || native) || !matches!(knn.mode, Mode::TopK(_)) {
        return 0;
    }
    knn.method_parameters
        .as_ref()
        .and_then(|m| m.nprobes)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
}

/// The beam a `disk_hnsw` field's top-k search keeps, at least `k`.
pub(super) fn beam(knn: &Knn, field: KnnField, k: usize) -> usize {
    if !field.disk_hnsw {
        return k;
    }
    knn.method_parameters
        .as_ref()
        .and_then(|m| m.ef_search)
        .and_then(|n| usize::try_from(n).ok())
        .map_or(k, |n| k.max(n))
}
