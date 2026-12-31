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

/// The `ef_search` a `faiss` field's walk takes from the query's
/// `method_parameters`, top-k and radial alike, in place of the one the index
/// recorded (the plugin's `faiss_wrapper.cpp`); `None` for another engine.
pub(super) fn faiss_ef_search(knn: &Knn, field: KnnField) -> Option<usize> {
    if field.engine != Engine::Faiss || field.exact_only {
        return None;
    }
    knn.method_parameters
        .as_ref()
        .and_then(|m| m.ef_search)
        .and_then(|n| usize::try_from(n).ok())
}

/// The search options of a top-k search of `field`: its `faiss` `ef_search`.
pub(super) fn options(knn: &Knn, field: KnnField) -> lucene_search::knn_search::KnnSearchOptions {
    lucene_search::knn_search::KnnSearchOptions::default()
        .with_native_ef_search(faiss_ef_search(knn, field))
}

#[cfg(test)]
mod tests {
    use crate::mapping::Mapping;

    fn knn(params: &str) -> super::Knn {
        let body = format!(r#"{{"query":{{"knn":{{"a":{{"vector":[1,2],{params}}}}}}}}}"#);
        let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
        let query = source.query.expect("a query");
        let mut found = None;
        super::super::visit(&query, None, &mut |knn, _| found = Some(knn.clone()));
        found.expect("a knn query")
    }

    #[test]
    fn only_a_faiss_field_walks_the_query_s_ef_search() {
        let m = Mapping::from_json(
            r#"{"properties":{"a":{"type":"knn_vector","dimension":2,"method":{"engine":"faiss","name":"hnsw"}},
            "b":{"type":"knn_vector","dimension":2,"method":{"engine":"lucene"}}}}"#,
        )
        .expect("mapping");
        let field = |f: &str| m.get(f).and_then(|f| f.knn).expect("knn field");
        let named = knn(r#""k":2,"method_parameters":{"ef_search":7}"#);
        let radial = knn(r#""max_distance":2,"method_parameters":{"ef_search":9}"#);
        assert_eq!(super::faiss_ef_search(&named, field("a")), Some(7));
        assert_eq!(super::faiss_ef_search(&radial, field("a")), Some(9));
        assert_eq!(super::faiss_ef_search(&knn(r#""k":2"#), field("a")), None);
        assert_eq!(super::faiss_ef_search(&named, field("b")), None);
        let exact = crate::mapping::KnnField {
            exact_only: true,
            ..field("a")
        };
        assert_eq!(super::faiss_ef_search(&named, exact), None);
        assert_eq!(super::options(&named, field("a")).native_ef_search, Some(7));
        assert_eq!(super::options(&named, field("b")).native_ef_search, None);
    }
}
