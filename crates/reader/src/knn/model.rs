//! A `knn` query over a field that names a trained model.

use super::{Engine, Failure, Knn, KnnField, MethodParameters, Mode, Space, engine, illegal};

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
        lucene_ivf::Similarity::DotProduct => Space::InnerProduct,
        _ => Space::L2,
    };
    let dimension = u32::try_from(model.dimension()).map_err(engine)?;
    Ok((
        KnnField {
            dimension,
            space,
            engine: Engine::Faiss,
        },
        model.nlist(),
    ))
}

/// What a query over a model-mapped field does not serve yet: a radial
/// search, a `filter` and `expand_nested_docs` are not recorded.
pub(super) fn check_model_query(knn: &Knn) -> Result<(), Failure> {
    let unserved = if !matches!(knn.mode, Mode::TopK(_)) {
        Some("a radial [knn] query over a model field")
    } else if knn.filter.is_some() {
        Some("a [knn] [filter] over a model field")
    } else if knn.expand_nested_docs {
        Some("[expand_nested_docs] over a model field")
    } else {
        None
    };
    match unserved {
        // ALLOC: error path; one message.
        Some(what) => Err(Failure::plain(
            "illegal_argument_exception",
            format!("{what} is not served by this node yet"),
        )),
        None => Ok(()),
    }
}

/// `method_parameters` against a Faiss `ivf` field: `nprobes` from one to
/// the model's cluster count; `ef_search` is not a parameter of the method.
pub(super) fn check_model_method(method: &MethodParameters, nlist: usize) -> Result<(), Failure> {
    if method.ef_search.is_some() {
        return Err(illegal(
            // ALLOC: error path; one message.
            "Parameters not valid for [FAISS]:[ivf]:[k] combination: [Validation Failed: 1: \
             Unknown parameter 'ef_search' found;]"
                .to_owned(),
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
