//! A `knn` query over a field that names a trained model.

use super::{Engine, Failure, Knn, KnnField, MethodParameters, engine, illegal};
use crate::mapping::Space;

/// The field a registered model gives a model-mapped field, and the model's
/// cluster count.
pub(super) fn model_field(id: &str) -> Result<(KnnField, usize), Failure> {
    let Some(model) = lucene_index::ivf_vectors::model(id) else {
        // ALLOC: error path; one message.
        return Err(Failure::plain(
            "illegal_state_exception",
            format!("model [{id}] is not loaded"),
        ));
    };
    let space = match model.similarity() {
        lucene_ivf::Similarity::DotProduct | lucene_ivf::Similarity::MaximumInnerProduct => {
            Space::InnerProduct
        }
        _ => Space::L2,
    };
    let dimension = u32::try_from(model.dimension()).map_err(engine)?;
    Ok((
        KnnField {
            dimension,
            space,
            engine: Engine::Faiss,
            byte: false,
            half_float: false,
            binary: false,
            disk_hnsw: false,
            exact_only: false,
            supports_rescore: false,
        },
        model.nlist(),
    ))
}

/// What a query over a model-mapped field does not serve yet:
/// `expand_nested_docs` is not recorded. A radial search and a `filter` are
/// answered as over a Faiss field of the model's space (no stock recording
/// of either over a model field exists).
pub(super) fn check_model_query(knn: &Knn, nested: bool) -> Result<(), Failure> {
    // Over a field that is not nested the query fails as it does over any other field.
    if !(knn.expand_nested_docs && nested) {
        return Ok(());
    }
    Err(Failure::plain(
        "illegal_argument_exception",
        "[expand_nested_docs] over a model field is not served by this node yet",
    ))
}

/// `method_parameters` against a Faiss `ivf` field: `nprobes` from one to
/// the model's cluster count; `ef_search` is not a parameter of the method.
pub(super) fn check_model_method(
    method: &MethodParameters,
    nlist: usize,
    mode: &str,
) -> Result<(), Failure> {
    if method.ef_search.is_some() {
        return Err(illegal(
            // ALLOC: error path; one message.
            format!(
                "Parameters not valid for [FAISS]:[ivf]:[{mode}] combination: [Validation Failed: 1: \
                 Unknown parameter 'ef_search' found;]"
            ),
        ));
    }
    let in_range = method
        .nprobes
        .is_none_or(|n| usize::try_from(n).is_ok_and(|n| (1..=nlist).contains(&n)));
    if in_range {
        return Ok(());
    }
    Err(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("a [nprobes] outside 1 to {nlist} is not served by this node yet"),
    ))
}
